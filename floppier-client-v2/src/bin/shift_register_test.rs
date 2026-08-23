#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

use defmt_rtt as _;
use embassy_rp::pio::Pio;
use embassy_time::Timer;
use floppier_client_v2::TIMER_RESOLUTION_US;
use panic_probe as _;

use embassy_executor::{Executor, Spawner};
use embassy_rp::peripherals::PIO0;
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1};
use embassy_rp::{Peri, clocks::ClockConfig, peripherals};
use static_cell::StaticCell;

use floppier_client_v2::floppy_drive::shift_register::SN74HC595;

embassy_rp::bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => embassy_rp::pio::InterruptHandler<PIO0>;
    DMA_IRQ_0 => embassy_rp::dma::InterruptHandler<DMA_CH0>, embassy_rp::dma::InterruptHandler<DMA_CH1>;
});

static CORE0_EXECUTOR: StaticCell<Executor> = StaticCell::new();

assign_resources::assign_resources! {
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

    {
        defmt::debug!("starting core 0 executor");

        // Spawn Core0 task to handle communication with the server over CAN and USB
        let executor = CORE0_EXECUTOR.init(Executor::new());
        executor.run(|spawner| spawner.spawn(main_core0(spawner, r.shift_register).unwrap()))
    }
}

#[embassy_executor::task]
async fn main_core0(_spawner: Spawner, r: ShiftRegisterResources) {
    let mut pio = Pio::new(r.pio, Irqs);
    let mut shift_register =
        SN74HC595::new(&mut pio.common, pio.sm0, (r.sin, r.rclk, r.sclk), r.oe);

    shift_register.set_output_enabled(true);

    loop {
        shift_register.write_byte_to_all(0b0000_0010);
        Timer::after_micros(TIMER_RESOLUTION_US).await;
        shift_register.write_byte_to_all(0b0000_0000);
        Timer::after_micros(TIMER_RESOLUTION_US).await;
    }
}
