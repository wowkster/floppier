use core::{
    mem::MaybeUninit,
    sync::atomic::{AtomicU32, Ordering},
};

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
use floppier_proto::ParallelMode;

use crate::{Irqs, ShiftRegisterResources};
use floppier_client_v2::{
    TIMER_RESOLUTION_US,
    floppy_drive::{Direction, DriveState, FloppyDrive, note::Note, shift_register::SN74HC595},
};

const MAX_DRIVE_COUNT: usize = 8;

struct StepExecutor {
    /// Shift register driver used to output all the drive states
    shift_register: SN74HC595<'static, PIO0, 0>,
    /// States of all the floppy drives
    floppy_drives: [FloppyDrive; MAX_DRIVE_COUNT],
    /// 16-bit channel mask for each drive where a 1 at index i means that the
    /// drive responds to events on channel i
    channel_associations: [u16; MAX_DRIVE_COUNT],
    /// Controls whether the drives should move across their entire length or
    /// step in place
    allow_movement: bool,
    parallel_mode: ParallelMode,
}

impl StepExecutor {
    fn clear(&mut self) {
        for floppy in &mut self.floppy_drives {
            floppy.set_note(None);
        }
    }

    /// Attempts to perform a reset on all the drives
    async fn reset_drives(&mut self) {
        self.shift_register.set_output_enabled(true);

        let mut state = DriveState::new(true, false, Direction::Reverse);
        self.shift_register.write_byte_to_all(state.into());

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

        state.set_drive_select(false);
        self.shift_register.write_byte_to_all(state.into());

        // the physical heads are now homed at track 0, so re-sync the
        // software position model
        for floppy in &mut self.floppy_drives {
            floppy.reset();
        }
    }

    fn set_note(&mut self, index: usize, note: Option<Note>) {
        assert!(index < MAX_DRIVE_COUNT);

        self.floppy_drives[index].set_note(note);
    }

    /// Ticks all the active drives and outputs their respective states to the
    /// shift register
    fn tick_drives(&mut self) {
        let mut drive_states = [DriveState::default(); MAX_DRIVE_COUNT];

        for (i, floppy) in self.floppy_drives.iter_mut().enumerate() {
            // higher number drive states should be placed earlier in the buffer
            drive_states[MAX_DRIVE_COUNT - i - 1] = floppy.tick(self.allow_movement);
        }

        self.shift_register
            .write_bytes(&drive_states.map(|s| s.into()));
    }
}

static mut STEP_EXECUTOR: MaybeUninit<StepExecutor> = MaybeUninit::uninit();

#[derive(Debug, defmt::Format)]
pub enum StepperCommand {
    /* ===== Lifecycle ===== */
    /// Stops all currently playing notes across all drives
    Halt,
    /// Performs a halt and also temporarily stops the step execution timer
    /// interrupt to resets all the drives to track 0 position
    ResetDrives,
    /* ===== Debug ===== */
    /// Sets the currently playing note for multiple drives
    SetDriveNotes {
        /// Each bit index represents a drive to be modified
        mask: u8,
        /// The note each drive should play
        note: Option<Note>,
    },
    /* ===== Configuration ===== */
    /// Configures whether the drive heads should move over their full range of
    /// motion or vibrate in place
    SetMovementEnabled(bool),
    /// Determines the behavior of the drive controller when multiple notes are
    /// active simultaneously
    SetParallelMode(ParallelMode),
    /// Overwrites the channel association mask for the given set of drives in
    /// the drive mask
    SetDriveAssociations {
        /// Each bit represents a drive to change the association for
        drive_mask: u8,
        /// Each bit represents a channel to respond to
        channel_mask: u16,
    },
    /* ===== Midi Events ===== */
    SetChannelState {
        channel: u8,
        note: Note,
        /// A value of zero sets the active note to None
        velocity: u8,
    },
    SetChannelPitchBend {
        channel: u8,
        value: i16,
    },
}

static STEPPER_COMMAND_CHANNEL: Channel<SpinlockRawMutex<0>, StepperCommand, 20> = Channel::new();

pub fn queue_stepper_command(cmd: StepperCommand) -> Result<(), StepperCommand> {
    STEPPER_COMMAND_CHANNEL
        .try_send(cmd)
        .map_err(|TrySendError::Full(e)| e)
}

#[embassy_executor::task]
pub async fn step_task(r: ShiftRegisterResources) {
    let mut pio = Pio::new(r.pio, Irqs);
    let shift_register = SN74HC595::new(&mut pio.common, pio.sm0, (r.sin, r.rclk, r.sclk), r.oe);

    // SAFETY: the interrupt where this mutable static is accessed is not yet
    // enabled, so it's not possible to create multiple mutible references
    unsafe {
        (&mut *&raw mut STEP_EXECUTOR).write(StepExecutor {
            shift_register,
            floppy_drives: [(); _].map(|_| FloppyDrive::default()),
            channel_associations: [0; _],
            allow_movement: true,
            parallel_mode: ParallelMode::default(),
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

        defmt::trace!("executing stepper command: {}", command);

        // disable timer interrupt so that we can safely access the executor
        // mutably without violating aliasing rules and without locking
        Interrupt::TIMER_IRQ_1.disable();

        {
            // SAFETY: we already initialized the step executor previously
            // within this function and we dont access the executor from
            // anywhere else other than the interrupt handler (which is
            // currently disabled)
            let executor = unsafe { (&mut *&raw mut STEP_EXECUTOR).assume_init_mut() };

            match command {
                StepperCommand::Halt => {
                    executor.clear();
                }
                StepperCommand::ResetDrives => {
                    executor.clear();
                    executor.reset_drives().await;
                }
                StepperCommand::SetDriveNotes { mask, note } => {
                    for i in 0..8 {
                        if mask & (1 << i) != 0 {
                            executor.set_note(i, note);
                        }
                    }
                }
                StepperCommand::SetMovementEnabled(enabled) => {
                    executor.allow_movement = enabled;
                }
                StepperCommand::SetParallelMode(mode) => {
                    executor.parallel_mode = mode;
                }
                StepperCommand::SetDriveAssociations {
                    drive_mask,
                    channel_mask,
                } => {
                    for i in 0..8 {
                        if drive_mask & (1 << i) != 0 {
                            executor.channel_associations[i] = channel_mask;
                        }
                    }
                }
                StepperCommand::SetChannelState {
                    channel,
                    note,
                    velocity,
                } => {
                    // assumptions: we can make some simplifying assumptions
                    // about the following algorithm such as the fact that the
                    // host controller should never play notes on multiple
                    // channels while there exists a drive asociated to more
                    // than one of the channels
                    //
                    // step 1: figure out how which drives are associated with
                    // the given channel
                    //
                    // step 2: based on the velocity, determine how many of the
                    // total number of drives should be engaged
                    //
                    // step 3: set notes for all engaged drives and disable all
                    // disengaged drives

                    let mut drive_mask = 0u8;

                    for i in 0..8 {
                        if executor.channel_associations[i] & (1 << channel as u16) != 0 {
                            drive_mask |= 1 << i;
                        }
                    }

                    let total = drive_mask.count_ones();
                    let engaged_count = if velocity == 0 {
                        0
                    } else {
                        (velocity as u32 * total) / 127 + 1
                    };

                    let mut configured_count = 0;
                    for i in 0..8 {
                        if drive_mask & (1 << i) != 0 {
                            executor
                                .set_note(i, (configured_count < engaged_count).then_some(note));
                            configured_count += 1;
                        }
                    }
                }
                StepperCommand::SetChannelPitchBend { channel, value } => defmt::todo!(),
            }
        }

        defmt::trace!("finished");

        // SAFETY: we dont hold the mutable reference after enabling interrupts
        unsafe { Interrupt::TIMER_IRQ_1.enable() };
    }
}

/// Gets executed every TIMER_RESOLUTION_US us to step all the floppy motors at
/// the right frequency. Disabled before init and during reset.
#[interrupt]
fn TIMER_IRQ_1() {
    let start_time = Instant::now();
    
    // clear force flag
    TIMER.intf().modify(|w| w.set_alarm(1, false));
    // clear the irq
    TIMER.intr().write(|w| w.set_alarm(1, true));

    // SAFETY: this memory is always initialized before use by the CORE1 main
    // task, and the interrupt is never enabled while another reference to this
    // memory is live
    #[allow(static_mut_refs)]
    let step_executor = unsafe { STEP_EXECUTOR.assume_init_mut() };
    step_executor.tick_drives();

    let next_alarm_timestamp = start_time + Duration::from_ticks(TIMER_RESOLUTION_US);

    static SUCCESSFUL_COUNT: portable_atomic::AtomicU32 = portable_atomic::AtomicU32::new(0);

    let elapsed_us = start_time.elapsed().as_ticks();
    if elapsed_us >= TIMER_RESOLUTION_US {
        // defmt::warn!(
        //     "[TIMER_IRQ_1] overran by {}us ({} executions since last overrun)",
        //     elapsed_us - TIMER_RESOLUTION_US,
        //     SUCCESSFUL_COUNT.swap(0, Ordering::Relaxed)
        // );
    } else {
        SUCCESSFUL_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    // set the alarm (implicitly arms it)
    TIMER
        .alarm(1)
        .write_value(next_alarm_timestamp.as_ticks() as u32);

    let now = Instant::now();

    // clear the alarm if we overran and force the interrupt instead to be
    // handled immediately
    if now > next_alarm_timestamp {
        TIMER.armed().write(|w| w.set_armed(0x2));
        TIMER.intf().modify(|w| w.set_alarm(1, true));
    }
}
