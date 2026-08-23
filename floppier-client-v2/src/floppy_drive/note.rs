use defmt::Format;
use num_enum::{IntoPrimitive, TryFromPrimitive};

use crate::TIMER_RESOLUTION_LOG2;

/// An enum of all the possible notes representable in MIDI
///
/// https://www.music.mcgill.ca/~ich/classes/mumt306/StandardMIDIfileformat.html#BMA1_3
#[allow(unused, non_camel_case_types)]
#[rustfmt::skip]
#[repr(u8)]
#[derive(Debug, Format, Default, Copy, Clone, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
pub enum Note {
    #[default]
    C_1, Cs_1, D_1, Ds_1, E_1, F_1, Fs_1, G_1, Gs_1, A_1, As_1, B_1,
    C0, Cs0, D0, Ds0, E0, F0, Fs0, G0, Gs0, A0, As0, B0,
    C1, Cs1, D1, Ds1, E1, F1, Fs1, G1, Gs1, A1, As1, B1,
    C2, Cs2, D2, Ds2, E2, F2, Fs2, G2, Gs2, A2, As2, B2,
    C3, Cs3, D3, Ds3, E3, F3, Fs3, G3, Gs3, A3, As3, B3,
    C4, Cs4, D4, Ds4, E4, F4, Fs4, G4, Gs4, A4, As4, B4,
    C5, Cs5, D5, Ds5, E5, F5, Fs5, G5, Gs5, A5, As5, B5,
    C6, Cs6, D6, Ds6, E6, F6, Fs6, G6, Gs6, A6, As6, B6,
    C7, Cs7, D7, Ds7, E7, F7, Fs7, G7, Gs7, A7, As7, B7,
    C8, Cs8, D8, Ds8, E8, F8, Fs8, G8, Gs8, A8, As8, B8,
    C9, Cs9, D9, Ds9, E9, F9, Fs9, G9,
}

impl Note {
    /// Convert a note to a period in microseconds
    pub const fn period_us(self) -> u32 {
        NOTE_TO_PERIOD_TABLE[self as usize]
    }

    /// Convert a note to its DDS phase accumulator increment (the amount added
    /// to a drive's 32-bit phase accumulator every timer tick).
    ///
    /// Notes that are not playable have an increment of 0.
    pub const fn phase_inc(self) -> u32 {
        NOTE_TO_PHASE_INC_TABLE[self as usize]
    }

    /// Certain notes are not playable due to the limitations of the hardware.
    /// e.x. Very low notes and very high notes do not sound good on the floppy drives and risk damaging them.
    ///
    /// Notes that are not playable are stored with a period of 0, and notes
    /// whose phase increment would exceed [`MAX_PHASE_INC`] are excluded at
    /// table build time.
    pub const fn is_playable(self) -> bool {
        self.phase_inc() != 0
    }
}

/// Table that maps MIDI note numbers to period in microseconds
///
/// https://www.sensorsone.com/frequency-to-period-calculator/
#[rustfmt::skip]
const NOTE_TO_PERIOD_TABLE: [u32;128] = [
    // C-1 to B-1
    0,      0,      0,      0,
    0,      0,      0,      0,
    0,      0,      0,      0,
    // C0 to B0
    61156,  57723,  54483,  51425,
    48539,  45815,  43243,  40816,
    38525,  36363,  34322,  32396,
    // C1 to B1
    30578,  28861,  27241,  25712,
    24269,  22907,  21621,  20408,
    19262,  18181,  17161,  16198,
    // C2 to B2
    15289,  14430,  13620,  12856,
    12134,  11453,  10810,  10204,
    9631,   9090,   8580,   8099,
    // C3 to B3
    7644,   7215,   6810,   6428,
    6067,   5726,   5405,   5102,
    4815,   4545,   4290,   4049,
    // C4 to B4
    3822,   3607,   3405,   3214,
    3033,   2863,   2702,   2551,
    2407,   2272,   2145,   2024,
    // C5 to B5
    1911,   1803,   1702,   1607,
    1516,   1431,   1351,   1275,
    1203,   1136,   1072,   1012,
    // C6 to B6
    955,    901,    851,    803,
    758,    715,    675,    637,
    601,    568,    536,    506,
    // C7 to B7
    477,    450,    425,    401,
    379,    357,    337,    318,
    300,    284,    268,    253,
    // C8 to B8
    238,    225,    212,    200,
    189,    178,    168,    159,
    150,    142,    134,    126,
    // C9 to G9
    0,      0,      0,      0,
    0,      0,      0,      0,
];

/// The largest allowed phase increment, corresponding to a half period of 4
/// timer ticks (i.e. a max note frequency of tick_rate / 8).
///
/// The direction select pin changes 3 ticks after a reversal is decided (which
/// always happens on the /STEP asserting edge), so every half period must be
/// at least 4 ticks long for the new direction to settle at least 1 tick
/// before the step-executing /STEP trailing edge. DDS half periods are the
/// floor/ceil of the true (fractional) half period, so enforcing this bound on
/// the increment guarantees the floor never drops below 4 ticks.
const MAX_PHASE_INC: u32 = 1 << 29;

/// Converts a note period in microseconds to a DDS phase accumulator
/// increment:
///
/// increment = 2^32 * timer_resolution_us / period_us
///           = (1 << (32 + TIMER_RESOLUTION_LOG2)) / period_us
///
/// One full 32-bit accumulator wrap corresponds to one full note period, and
/// the square wave output is the accumulator MSB (50% duty for free). Unlike
/// the previous integer tick division, the *average* output frequency is exact
/// (resolution of tick_rate / 2^32 ~= 15 uHz); the cost is that each edge is
/// quantized to the nearest tick (half periods alternate between the floor and
/// ceil of the true value).
const fn phase_inc_from_period(period_us: u32) -> u32 {
    if period_us == 0 {
        return 0;
    }

    let inc = (1u64 << (32 + TIMER_RESOLUTION_LOG2)) / period_us as u64;

    if inc > MAX_PHASE_INC as u64 {
        // too fast to satisfy the direction setup time requirement
        return 0;
    }

    inc as u32
}

/// Table that maps MIDI note numbers to DDS phase accumulator increments
const NOTE_TO_PHASE_INC_TABLE: [u32; 128] = const {
    let mut table = [0u32; _];

    let mut i = 0;
    while i < table.len() {
        table[i] = phase_inc_from_period(NOTE_TO_PERIOD_TABLE[i]);
        i += 1;
    }

    table
};

const _: () = {
    // A4 = 2^36 / 2272us
    assert!(Note::A4.phase_inc() == 30_246_248);
    // lowest and highest playable notes at a 16us timer resolution
    assert!(Note::C0.is_playable());
    assert!(Note::As8.is_playable());
    // B8 (7902 Hz) exceeds the tick_rate / 8 = 7812.5 Hz ceiling
    assert!(!Note::B8.is_playable());

    let mut i = 0;
    while i < NOTE_TO_PHASE_INC_TABLE.len() {
        assert!(NOTE_TO_PHASE_INC_TABLE[i] <= MAX_PHASE_INC);
        i += 1;
    }
};
