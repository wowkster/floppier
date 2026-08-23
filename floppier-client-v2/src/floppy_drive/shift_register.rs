use core::u32;

use embassy_rp::{
    Peri,
    gpio::{Level, Output, Pin},
    pio::{Common, Config, Direction, Instance, PioPin, StateMachine},
};
use embedded_hal::digital::OutputPin;
use fixed::traits::ToFixed;
use pio::ProgramWithDefines;

/// This is a sync driver for the 74HC595 shift register from TI. It uses the
/// PIO subsystem to output data to multiple shift registers in series faster
/// than it could be done in software.
///
/// https://www.ti.com/lit/ds/symlink/sn74hc595.pdf
pub struct SN74HC595<'d, P: Instance, const S: usize> {
    sm: StateMachine<'d, P, S>,
    output_enable: Output<'d>,
}

impl<'d, P: Instance, const S: usize> SN74HC595<'d, P, S> {
    pub fn new(
        common: &mut Common<'d, P>,
        mut sm: StateMachine<'d, P, S>,
        (serial_input, storage_clock, serial_clock): (
            Peri<'d, impl PioPin>,
            Peri<'d, impl PioPin>,
            Peri<'d, impl PioPin>,
        ),
        oe: Peri<'d, impl Pin>,
    ) -> Self {
        let ProgramWithDefines { program, .. } = pio::pio_file!("src/floppy_drive/sn74hc595.pio");
        let program = common.load_program(&program);

        let mut output_enable = Output::new(oe, Level::High);
        output_enable.set_high();

        let (serial_input, storage_clock, serial_clock) = (
            common.make_pio_pin(serial_input),
            common.make_pio_pin(storage_clock),
            common.make_pio_pin(serial_clock),
        );

        let mut cfg = Config::default();
        cfg.use_program(&program, &[]);
        cfg.set_set_pins(&[&storage_clock, &serial_clock]);
        cfg.set_out_pins(&[&serial_input]);
        cfg.clock_divider = 320.to_fixed();
        cfg.shift_out.auto_fill = true;
        
        sm.set_config(&cfg);

        sm.set_pin_dirs(
            Direction::Out,
            &[&storage_clock, &serial_clock, &serial_input],
        );
        sm.set_pins(Level::Low, &[&storage_clock, &serial_clock, &serial_input]);

        sm.set_enable(true);

        Self { sm, output_enable }
    }

    #[inline]
    pub fn set_output_enabled(&mut self, enabled: bool) {
        // Output is active low
        self.output_enable.set_state((!enabled).into()).unwrap();
    }

    pub fn write_byte_to_all(&mut self, data: u8) {
        let data = data.reverse_bits();
        let value = u32::from_ne_bytes([data, data, data, data]);

        self.sm.tx().push(value);
        self.sm.tx().push(value);
    }

    pub fn write_bytes(&mut self, data: &[u8; 8]) {
        self.sm.tx().push(u32::from_le_bytes([
            data[0].reverse_bits(),
            data[1].reverse_bits(),
            data[2].reverse_bits(),
            data[3].reverse_bits(),
        ]));
        self.sm.tx().push(u32::from_le_bytes([
            data[4].reverse_bits(),
            data[5].reverse_bits(),
            data[6].reverse_bits(),
            data[7].reverse_bits(),
        ]));
    }
}
