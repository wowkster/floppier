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

use defmt_rtt as _;
use panic_probe as _;

use embassy_executor::{Executor, Spawner};
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1};
use embassy_rp::{Peri, clocks::ClockConfig, peripherals};
use embassy_rp::{
    multicore::{Stack, spawn_core1},
    peripherals::{PIO0, WATCHDOG},
    watchdog::Watchdog,
};
use embassy_time::{Duration, Instant, Timer};
use static_cell::StaticCell;

use crate::tasks::{can, heartbeat, leds, monitor, step};

mod tasks;


embassy_rp::bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => embassy_rp::pio::InterruptHandler<PIO0>;
    ADC_IRQ_FIFO => embassy_rp::adc::InterruptHandler;
    DMA_IRQ_0 => embassy_rp::dma::InterruptHandler<DMA_CH0>, embassy_rp::dma::InterruptHandler<DMA_CH1>;
});

static CORE0_EXECUTOR: StaticCell<Executor> = StaticCell::new();

static CORE1_EXECUTOR: StaticCell<Executor> = StaticCell::new();
static mut CORE1_STACK: Stack<{ 1024 * 4 }> = Stack::new();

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
        pio: PIO0,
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

    defmt::info!(
        "reboot_resason: {}",
        embassy_rp::pac::WATCHDOG.reason().read()
    );

    let p = embassy_rp::init(Config::new(ClockConfig::crystal(12_000_000)));
    let r = split_resources!(p);

    // Spawn Core1 task to accept lifecycle commands and drive step execution
    spawn_core1(
        p.CORE1,
        unsafe { &mut *core::ptr::addr_of_mut!(CORE1_STACK) },
        move || {
            defmt::debug!("starting core 1 executor");

            let executor = CORE1_EXECUTOR.init(Executor::new());
            executor.run(|spawner| spawner.spawn(main_core1(spawner, r.shift_register).unwrap()))
        },
    );

    {
        defmt::debug!("starting core 0 executor");

        // Spawn Core0 task to handle communication with the server over CAN and USB
        let executor = CORE0_EXECUTOR.init(Executor::new());
        executor.run(|spawner| {
            spawner.spawn(main_core0(spawner, r.can, r.led, r.monitor, p.WATCHDOG).unwrap())
        })
    }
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
    watchdog.start(Duration::from_millis(500));

    spawner.spawn(can::can_task(can).unwrap());
    spawner.spawn(leds::leds_task(leds).unwrap());
    spawner.spawn(monitor::monitoring_task(monitor).unwrap());
    spawner.spawn(heartbeat::heartbeat_task().unwrap());

    loop {
        watchdog.feed(Duration::from_millis(500));
        Timer::after_millis(100).await;
    }
}

#[embassy_executor::task]
pub async fn main_core1(spawner: Spawner, shift_register: ShiftRegisterResources) {
    spawner.spawn(step::step_task(shift_register).unwrap());
}
