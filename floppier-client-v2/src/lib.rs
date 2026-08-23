#![no_std]
#![feature(impl_trait_in_assoc_type)]

/// log2 of the step timer resolution in microseconds.
///
/// The resolution MUST remain a power of two: the DDS phase increment table in
/// `floppy_drive::note` is derived as
/// `(1 << (32 + TIMER_RESOLUTION_LOG2)) / period_us`, using a shift in place
/// of a multiply-then-divide. If a non-power-of-two resolution is ever needed,
/// change that formula back to `(2^32 * TIMER_RESOLUTION_US) / period_us` and
/// define `TIMER_RESOLUTION_US` directly.
pub const TIMER_RESOLUTION_LOG2: u32 = 4;

/// Period of the step execution timer interrupt (= tick rate of 62.5 kHz)
pub const TIMER_RESOLUTION_US: u64 = 1 << TIMER_RESOLUTION_LOG2;

pub mod floppy_drive;