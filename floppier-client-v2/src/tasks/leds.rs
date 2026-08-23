use embassy_rp::gpio::{Level, Output};
use embassy_time::Timer;

use crate::{LedResources, tasks::heartbeat::heartbeat_detected};

/// Blinks the user LED on startup
#[embassy_executor::task]
pub async fn leds_task(leds: LedResources) {
    let mut led = Output::new(leds.user, Level::Low);

    for _ in 0..3 {
        led.set_high();
        Timer::after_millis(100).await;
        led.set_low();
        Timer::after_millis(100).await;
    }

    Timer::after_millis(400).await;

    loop {
        led.set_level(Level::from(!heartbeat_detected()));
        Timer::after_millis(100).await;
    }
}
