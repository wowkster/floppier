#![no_std]

use embedded_can::StandardId;

/// First 3 bits of the standard CAN ID. Encodes the high level category of
/// message being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, num_enum::TryFromPrimitive)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum MessageCategory {
    Control = 0b000,
    Status = 0b001,
    SetDriveState = 0b010,
    Midi = 0b100,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, num_enum::TryFromPrimitive)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum ControlMessageKind {
    /// All drives should immediately stop
    Halt,
    /// A message sent periodically from the host to all devices to demonstrate
    /// its presence on the bus
    Heartbeat,
    /// Resets all drives to their mechanical zero position (by forcing all the
    /// drive heads to move back for 160+ steps)
    Reset,
    /// Configures a set of drives to respond to a set of channels (using a mask)
    SetDriveAssociations,
    /// Configures whether or not movement should be enabled for the target
    /// device (applies to all drives on the controller)
    SetMovementEnabled,
    /// Configures the behavior of the target device when multiple notes are
    /// active at once
    SetParallelMode,
}

impl TryFrom<StandardId> for ControlMessageKind {
    type Error = num_enum::TryFromPrimitiveError<Self>;

    fn try_from(value: StandardId) -> Result<Self, Self::Error> {
        Self::try_from(((value.as_raw() as u8) >> 4) & 0xF)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, num_enum::TryFromPrimitive)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum StatusMessageKind {
    /// The host can send an RTR frame with this ID to request that a device
    /// announce its presence on the bus (presence detection). This frame is not
    /// sent periodically like the control
    /// [`Heartbeat`](ControlMessageKind::Heartbeat) frame.
    Presence,
    /// Sent by devices periodically to signal certain status info (like MCU
    /// temperature and input voltages)
    General,
    /// Sent by a device to signal that it has finished performing its drive
    /// reset
    Ready,
}

impl TryFrom<StandardId> for StatusMessageKind {
    type Error = num_enum::TryFromPrimitiveError<Self>;

    fn try_from(value: StandardId) -> Result<Self, Self::Error> {
        Self::try_from(((value.as_raw() as u8) >> 4) & 0xF)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, num_enum::TryFromPrimitive)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum MidiMessageKind {
    NoteOff = 0b1000,
    NoteOn = 0b1001,
    PitchBend = 0b1110,
}

impl TryFrom<StandardId> for MidiMessageKind {
    type Error = num_enum::TryFromPrimitiveError<Self>;

    fn try_from(value: StandardId) -> Result<Self, Self::Error> {
        Self::try_from(((value.as_raw() >> 4) & 0xF) as u8)
    }
}

#[extension_trait::extension_trait]
pub impl StandardIdExt for StandardId {
    fn message_category(
        self,
    ) -> Result<MessageCategory, num_enum::TryFromPrimitiveError<MessageCategory>> {
        MessageCategory::try_from(((self.as_raw() >> 8) & 0x7) as u8)
    }

    fn upper_nibble(self) -> u8 {
        (self.as_raw() as u8) >> 4
    }

    fn lower_nibble(self) -> u8 {
        (self.as_raw() as u8) & 0xF
    }
}

// =================================================================

#[derive(Debug, Default, serde::Serialize, serde::Deserialize, num_enum::TryFromPrimitive)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ParallelMode {
    /// Use only the first note in the chord
    #[default]
    Collapse,

    /// Synthesize a chord by combining the notes and sampling the composed sinusoid
    Synthesize,

    /// Distribute the notes across the available drives
    Distribute,
}
