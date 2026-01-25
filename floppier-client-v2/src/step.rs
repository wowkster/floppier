use core::mem::MaybeUninit;

use embassy_executor::Spawner;
use embassy_rp::{
    interrupt,
    interrupt::{InterruptExt, Priority},
    pac::{Interrupt, TIMER},
    peripherals::PIO0,
    pio::Pio,
    spinlock_mutex::SpinlockRawMutex,
};
use embassy_sync::channel::{Channel, TrySendError};
use embassy_time::{Duration, Instant, Timer};

use crate::{
    Irqs, ShiftRegisterResources, TIMER_RESOLUTION_US,
    floppy_drive::{Direction, DriveState, FloppyDrive},
    note::Note,
    shift_register::SN74HC595,
};

const MAX_DRIVE_COUNT: usize = 8;

struct StepExecutor {
    /// Shift register driver used to output all the drive states
    shift_register: SN74HC595<'static, PIO0, 0>,
    /// States of all the floppy drives
    floppy_drives: [FloppyDrive; MAX_DRIVE_COUNT],
}

impl StepExecutor {
    fn clear(&mut self) {
        for floppy in &mut self.floppy_drives {
            floppy.set_note(None);
        }
    }

    /// Attempts to perform a reset on all the drives
    async fn reset_drives(&mut self) {
        let mut state = DriveState::new(true, false, Direction::Reverse);

        for _ in 0..3 {
            for _ in 0..FloppyDrive::NUM_TRACKS {
                state.set_step(true);
                self.shift_register.write_byte_to_all(state.into());
                Timer::after_millis(3).await;

                state.set_step(false);
                self.shift_register.write_byte_to_all(state.into());
                Timer::after_millis(3).await;
            }

            state.set_direction(state.direction().inverse());

            Timer::after_millis(200).await;
        }
    }

    fn set_active_note(&mut self, index: usize, note: Note) {
        todo!()
    }

    fn tick_drives(&mut self) {
        let mut drive_states = [DriveState::default(); MAX_DRIVE_COUNT];

        todo!()
    }
}

static mut STEP_EXECUTOR: MaybeUninit<StepExecutor> = MaybeUninit::uninit();

async fn with_step_executor<R>(f: impl AsyncFnOnce(&mut StepExecutor) -> R) -> R {
    let was_enabled = Interrupt::TIMER_IRQ_1.is_enabled();

    Interrupt::TIMER_IRQ_1.disable();
    let step_executor = unsafe { STEP_EXECUTOR.assume_init_mut() };

    let r = f(step_executor).await;

    // required to prevent UB?
    drop(step_executor);
    if was_enabled {
        unsafe { Interrupt::TIMER_IRQ_1.enable() };
    }

    r
}

pub enum StepperCommand {
    /// Stops all currently playing notes across all drives
    Halt,
    /// Performs a halt and also temporarily stops the step execution timer
    /// interrupt to resets all the drives to track 0 position
    ResetDrives,
    /// Sets the currently playing note for multiple drives
    SetDriveNotes {
        /// Each bit index represents a drive to be modified
        mask: u8,
        /// The note each drive should play
        note: Note,
    },
}

struct FifoFull;

static STEPPER_COMMAND_CHANNEL: Channel<SpinlockRawMutex<0>, StepperCommand, 20> = Channel::new();

pub fn queue_stepper_command(cmd: StepperCommand) -> Result<(), StepperCommand> {
    STEPPER_COMMAND_CHANNEL
        .try_send(cmd)
        .map_err(|TrySendError::Full(e)| e)
}

#[embassy_executor::task]
pub async fn main_core1(spawner: Spawner, r: ShiftRegisterResources) {
    let mut pio = Pio::new(r.pio, Irqs);
    let shift_register = SN74HC595::new(&mut pio.common, pio.sm0, (r.sin, r.sclk, r.rclk), r.oe);

    // SAFETY: the interrupt where this mutable static is accessed is not yet
    // enabled, so it's not possible to create multiple mutible references
    unsafe {
        STEP_EXECUTOR.write(StepExecutor {
            shift_register,
            floppy_drives: [(); _].map(|_| Default::default()),
        })
    };

    // Allow timer interrupt to be raised
    TIMER.inte().modify(|w| w.set_alarm(1, true));
    // Force the timer interrupt flag to be set so we start ticking as soon as
    // the interrupt is unmasked
    TIMER.intf().modify(|w| w.set_alarm(1, true));

    // Unmask step execution timer interrupt
    // SAFETY: called after shift register initialization
    unsafe {
        Interrupt::TIMER_IRQ_1.set_priority(Priority::P0);
        Interrupt::TIMER_IRQ_1.enable();
    }

    let command_rx = STEPPER_COMMAND_CHANNEL.receiver();

    loop {
        let command = command_rx.receive().await;

        with_step_executor(async move |executor| match command {
            StepperCommand::Halt => {
                executor.clear();
            }
            StepperCommand::ResetDrives => {
                executor.clear();
                executor.reset_drives().await;
            }
            StepperCommand::SetDriveNotes { mask, note } => {
                for i in 0..8 {
                    let present = ((mask >> i) & 1) != 0;

                    if present {
                        executor.set_active_note(i, note);
                    }
                }
            }
        })
        .await;
    }
}

/// Gets executed every TIMER_RESOLUTION_US us to step all the floppy motors at
/// the right frequency. Disabled before init and during reset.
#[allow(static_mut_refs, non_snake_case)]
#[interrupt]
fn TIMER_IRQ_1() {
    // clear force flag
    TIMER.intf().modify(|w| w.set_alarm(1, false));
    // clear the irq
    TIMER.intr().write(|w| w.set_alarm(1, true));

    // SAFETY: this memory is always initialized before use by the CORE1 main
    // task, and the interrupt is never enabled while it is in use elsewhere
    let step_executor = unsafe { STEP_EXECUTOR.assume_init_mut() };

    let start_time = Instant::now();

    step_executor.tick_drives();

    let next_alarm_timestamp = {
        let delta = start_time.elapsed();
        let time_to_next = Duration::from_ticks(TIMER_RESOLUTION_US)
            .checked_sub(delta)
            .unwrap_or(Duration::MIN);

        Instant::now() + time_to_next
    };

    // this lock is for time-criticality
    cortex_m::interrupt::free(|_| {
        // set the alarm (implicitly arms it)
        TIMER
            .alarm(1)
            .write(|w| *w = (next_alarm_timestamp.as_ticks() & 0xFFFFFFFF) as u32);

        let now = Instant::now();

        // clear the alarm if we overran and force the interrupt instead to be
        // handled immediately
        if now > next_alarm_timestamp {
            TIMER.armed().write(|w| w.set_armed(1));
            TIMER.intf().modify(|w| w.set_alarm(1, true))
        }
    });
}
