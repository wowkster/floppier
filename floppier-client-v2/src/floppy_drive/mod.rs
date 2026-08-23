use core::fmt::Debug;
use defmt::Format;

use crate::floppy_drive::note::Note;

pub mod note;
pub mod shift_register;

/// Floppy drive specification:
/// http://www.bitsavers.org/pdf/mitsubishi/floppy/MF355/UGD-0489A_MF355B_Specifications_Sep86.pdf
#[derive(Debug, Format, Default)]
pub struct FloppyDrive {
    current_note: Option<Note>,
    current_note_tick: u32,
    current_state: bool,
    /// DDS phase accumulator; one full wrap = one note period, and the step
    /// output level is the MSB. The average output frequency is exact, at the
    /// cost of up to 1 tick of jitter on individual edges.
    phase_acc: u32,
    /// Amount added to `phase_acc` every tick, cached from the note table at
    /// note-on (this is where a per-drive detune multiplier would hook in)
    phase_inc: u32,
    current_position: u8,
    current_direction: Direction,
    current_direction_tick: u32,
}

impl FloppyDrive {
    pub const NUM_TRACKS: u8 = 80;
    pub const MAX_POSITION_MOVEMENT: u8 = 156;
    pub const MIN_POSITION_MOVEMENT: u8 = 2;
    pub const MAX_POSITION_STILL: u8 = 81;
    pub const MIN_POSITION_STILL: u8 = 79;

    pub fn set_note(&mut self, note: Option<Note>) {
        self.current_note = note.filter(|note| note.is_playable());
        self.phase_inc = match self.current_note {
            Some(note) => note.phase_inc(),
            None => 0,
        };
        // start the accumulator with the MSB matching the persisted output
        // level, so a note change lengthens the in-flight half cycle instead
        // of emitting a runt pulse, and `current_position`/`current_state`
        // keep changing in lockstep (their shared parity is what keeps
        // direction reversals on the /STEP asserting edge)
        self.phase_acc = if self.current_state { 1 << 31 } else { 0 };
        self.current_note_tick = 0;
    }

    /// Resets the drive model back to its power-on state. Should only be
    /// called once the physical head is known to be at track 0.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn tick(&mut self, allow_movement: bool) -> DriveState {
        if self.current_note.is_none() {
            return DriveState::new(false, self.current_state, self.current_direction);
        }

        self.current_note_tick += 1;
        self.current_direction_tick += 1;
        let drive_select = self.current_note_tick > 1;

        if drive_select {
            self.phase_acc = self.phase_acc.wrapping_add(self.phase_inc);

            if (self.phase_acc >> 31 != 0) != self.current_state {
                self.toggle_step(allow_movement);
            }
        }

        let direction = if self.current_direction_tick > 2 {
            self.current_direction
        } else {
            self.current_direction.inverse()
        };

        DriveState::new(drive_select, self.current_state, direction)
    }

    fn toggle_step(&mut self, allow_movement: bool) {
        let (min_position, max_position) = if allow_movement {
            (Self::MIN_POSITION_MOVEMENT, Self::MAX_POSITION_MOVEMENT)
        } else {
            (Self::MIN_POSITION_STILL, Self::MAX_POSITION_STILL)
        };

        if self.current_position >= max_position {
            self.current_direction = Direction::Reverse;
            self.current_direction_tick = 0;
        } else if self.current_position <= min_position {
            self.current_direction = Direction::Forward;
            self.current_direction_tick = 0;
        }

        match self.current_direction {
            Direction::Forward => self.current_position += 1,
            Direction::Reverse => self.current_position -= 1,
        }

        self.current_state = !self.current_state;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Format)]
#[repr(u8)]
pub enum Direction {
    #[default]
    Forward = 0, // logical 0 (actually HI)
    Reverse = 1, // logical 1 (actually LO)
}

impl Direction {
    pub const fn inverse(self) -> Self {
        match self {
            Direction::Forward => Self::Reverse,
            Direction::Reverse => Self::Forward,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, defmt::Format)]
#[repr(transparent)]
pub struct DriveState(u8);

impl DriveState {
    #[inline]
    pub fn new(drive_select: bool, step: bool, direction: Direction) -> Self {
        let mut this = Self(0);

        this.set_drive_select(drive_select);
        this.set_step(step);
        this.set_direction(direction);

        this
    }

    #[inline]
    pub fn direction(&self) -> Direction {
        match ((self.0 & !0xFB) >> 2) == 0 {
            // active low
            false => Direction::Forward,
            true => Direction::Reverse,
        }
    }

    #[inline]
    pub fn set_drive_select(&mut self, drive_select: bool) {
        // active low
        self.0 = (self.0 & 0xFE) | !drive_select as u8;
    }

    #[inline]
    pub fn set_step(&mut self, step: bool) {
        // active low
        self.0 = (self.0 & 0xFD) | ((!step as u8) << 1);
    }

    #[inline]
    pub fn set_direction(&mut self, direction: Direction) {
        // active low so invert
        self.0 = (self.0 & 0xFB) | ((direction.inverse() as u8) << 2);
    }

    #[inline]
    pub fn as_u8(self) -> u8 {
        self.0
    }
}

impl From<DriveState> for u8 {
    fn from(value: DriveState) -> Self {
        value.0
    }
}
