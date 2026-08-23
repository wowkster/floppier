use embassy_rp::gpio::Pull;
use embassy_time::Timer;
use floppier_proto::StatusMessageKind;

use crate::{Irqs, MonitorResources, tasks::can};

/// Reads the current temperature and intput voltaghe from the ADC and reports
/// it over the CAN bus
#[embassy_executor::task]
pub async fn monitoring_task(r: MonitorResources) {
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

        // SAFETY: types have same size and alignment so this is fine
        let data = unsafe {
            core::mem::transmute::<[[u8; 4]; 2], [u8; 8]>([
                temperature_scaled.to_be_bytes(),
                voltage_scaled.to_be_bytes(),
            ])
        };

        can::queue_status_message(StatusMessageKind::General, &data).ok();

        // this operation is pretty CPU intensive without an FPU so we don't
        // poll very often. we could honestly reduce this even further if we
        // wanted to.
        Timer::after_millis(1000).await;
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
