//! This is the main firmware binary for the floppier master drive stack
//! controller.
//!
//! The drive stack controller is responsible for communicating with the
//! composer to handle sending status updates, accepting new drive
//! configurations, accepting lifecycle commands (resetting drives), and of
//! course accepting MIDI events.
//!
//! The drive controller keeps an in memory configuration structure which
//! tracks which of its 8 drive ports are populated as well as the relationship
//! between drives through up to 8 drive groups. Drive groups are the constructs
//! that actually have a note state. All drives within the same group get
//! updated at some interval based on their current note frequency, and all
//! drives recieve the same step edge pulses. This saves computational cost by
//! reducing redundant work for drives that follow the same MIDI track.
//!
//! CORE0 handles communication with the composer server via USB or CAN bus.
//!
//! CORE1 handles driving the stepper motors and is much more interesting. The
//! core runs a main async task which listens for updates to the shift register
//! state as well as requests to perform life cycle commands like resetting or
//! halting drives.

#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

use core::{
    cell::{Cell, RefCell},
    mem::MaybeUninit,
};

use critical_section::Mutex;
use defmt_rtt as _;
use embassy_executor::{Executor, InterruptExecutor, Spawner};
use embassy_futures::select::{Either, select};
use embassy_rp::{
    Peri,
    gpio::{Level, Output, Pull},
    peripherals,
};
use embassy_rp::{
    interrupt::{InterruptExt, Priority},
    multicore::{Stack, spawn_core1},
    pac::{self, Interrupt},
    peripherals::{PIO0, WATCHDOG},
    pio::Pio,
    spinlock_mutex::SpinlockRawMutex,
    watchdog::Watchdog,
};
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use embedded_hal::delay::DelayNs;
use floppier_client_v2::shift_register::SN74HC595;
use floppier_proto::{
    ControlMessageKind, FloppierC2SMessage, FloppierS2CMessage, LimitedMidiMessage, MidiEvent,
    SetConfig,
};
use futures::FutureExt;
use heapless::Vec;
use mcp2518fd::{id::StandardId, message::tx::TxMessage};
use panic_probe as _;
use static_cell::StaticCell;
use usb_device::{class_prelude::*, prelude::*};
use usbd_serial::SerialPort;

use crate::step::{StepperCommand, queue_stepper_command};

mod can;
mod floppy_drive;
mod note;
mod step;

pub const TIMER_RESOLUTION_US: u64 = 20;

embassy_rp::bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => embassy_rp::pio::InterruptHandler<PIO0>;
    ADC_IRQ_FIFO => embassy_rp::adc::InterruptHandler;
});

static CORE0_EXECUTOR: StaticCell<Executor> = StaticCell::new();

static CORE1_EXECUTOR: StaticCell<Executor> = StaticCell::new();
static mut CORE1_STACK: Stack<{ 1024 * 32 }> = Stack::new();

assign_resources::assign_resources! {
    // led signaling
    led: LedResources {
        user: PIN_25,
    },
    // input monitoring
    monitor: MonitorResources {
        adc: ADC,
        mon_5v: PIN_26,
        mon_temp: ADC_TEMP_SENSOR,
    },
    /// MCP2518FD CAN Bus Driver
    can: CanResources {
        spi: SPI1,
        sclk: PIN_14,
        mosi: PIN_15,
        miso: PIN_12,
        cs: PIN_13,
        tx_dma: DMA_CH0,
        rx_dma: DMA_CH1,
        n_int: PIN_11,
    },
    /// SN74HC595 Shift Register
    shift_register: ShiftRegisterResources {
        pio: PIO1,
        oe: PIN_16,
        rclk: PIN_17,
        sclk: PIN_18,
        sin: PIN_19,
        trk0: PIN_20,
    }
}

#[cortex_m_rt::entry]
fn entrypoint() -> ! {
    use embassy_rp::config::Config;

    defmt::info!("Floppier Client 2 v{}", env!("CARGO_PKG_VERSION"));

    let p = embassy_rp::init(Config::default());
    let r = split_resources!(p);

    // Spawn Core1 task to accept lifecycle commands and drive step execution
    spawn_core1(
        p.CORE1,
        unsafe { &mut *core::ptr::addr_of_mut!(CORE1_STACK) },
        move || {
            let executor = CORE1_EXECUTOR.init(Executor::new());
            executor.run(|spawner| spawner.must_spawn(main_core1(spawner, r.shift_register)))
        },
    );

    // Spawn Core0 task to handle communication with the server over CAN and USB
    let executor = CORE0_EXECUTOR.init(Executor::new());
    executor
        .run(|spawner| spawner.must_spawn(main_core0(spawner, r.can, r.led, r.monitor, p.WATCHDOG)))
}

#[embassy_executor::task]
async fn main_core0(
    spawner: Spawner,
    can: CanResources,
    leds: LedResources,
    monitor: MonitorResources,
    watchdog: Peri<'static, WATCHDOG>,
) {
    let mut watchdog = Watchdog::new(watchdog);
    watchdog.pause_on_debug(true);
    watchdog.start(Duration::from_millis(200));

    spawner.spawn(can::can_task(can));
    spawner.spawn(leds_task(leds));
    spawner.spawn(monitoring_task(monitor));
    spawner.spawn(heartbeat_task());

    loop {
        watchdog.feed();
        Timer::after_millis(100).await;
    }
}

/// Blinks the user LED on startup
#[embassy_executor::task]
async fn leds_task(leds: LedResources) {
    let led = Output::new(leds.user, Level::Low);

    for _ in 0..3 {
        led.set_high();
        Timer::after_millis(100).await;
        led.set_low();
        Timer::after_millis(100).await;
    }
}

/// Reads the current temperature and intput voltaghe from the ADC and reports
/// it over the CAN bus
#[embassy_executor::task]
async fn monitoring_task(r: MonitorResources) {
    use embassy_rp::adc::{Adc, Channel, Config};

    let mut adc = Adc::new(r.adc, Irqs, Config::default());

    let mut temp_channel = Channel::new_temp_sensor(r.mon_temp);
    let mut voltage_channel = Channel::new_pin(r.mon_5v, Pull::None);

    loop {
        let temperature_raw = adc
            .read(&mut temp_channel)
            .await
            .expect("Failed to read ADC temp sensor");
        let voltage_raw = adc
            .read(&mut voltage_channel)
            .await
            .expect("Failed to read ADC 5V voltage");

        let temperature_scaled = convert_to_celsius(temperature_raw);
        let voltage_scaled = convert_to_volts(voltage_raw);

        // this operation is pretty CPU intensive without an FPU so we don't
        // poll very often. we could honestly reduce this even further if we
        // wanted to.
        Timer::after_millis(250).await;

        can::queue_control_message(
            ControlMessageKind::Status,
            StatusFrame::new()
                .with_mon_temp(temperature_scaled)
                .with_mon_5v(voltage_scaled)
                .into_bytes(),
        )
        .ok();
    }
}

#[inline]
/// scales the raw ADC reading into the ADC input range of [0V,3.3V)
const fn scale_to_3_3v(raw: u16) -> f32 {
    raw as f32 * 3.3 / 4096.0
}

#[inline]
const fn convert_to_celsius(raw: u16) -> f32 {
    // according to chapter 12.4.6. Temperature Sensor in RP2350 datasheet
    27.0 - (scale_to_3_3v(raw) - 0.706) / 0.001721
}

#[inline]
const fn convert_to_volts(raw: u16) -> f32 {
    // reverses the 2x voltage divider
    scale_to_3_3v(raw) * 2.
}

static HEARTBEAT_CHANNEL: Channel<SpinlockRawMutex<2>, (), 2> = Channel::new();

#[embassy_executor::task]
async fn heartbeat_task() {
    const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(100);

    let heatbeat_rx = HEARTBEAT_CHANNEL.receiver();
    let mut deadline = Instant::now() + HEARTBEAT_INTERVAL;

    loop {
        match select(heatbeat_rx.receive(), Timer::at(deadline)).await {
            Either::First(_) => {
                deadline = Instant::now() + HEARTBEAT_INTERVAL;
            }
            Either::Second(_) => {
                queue_stepper_command(StepperCommand::Halt).ok();
            }
        }
    }
}
