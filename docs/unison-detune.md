# Unison Detune ("Chorus") for Multi-Drive Channels

**Status:** the DDS phase-accumulator core (section 3) is implemented in
`floppier-client-v2` (single voice, no detune); the detune spread, `ParallelMode`
variant, and host plumbing are still pending. The timer resolution has since been
changed from 20µs to **16µs** (62.5 kHz tick, power of two so the increment
derivation is a pure shift — see `TIMER_RESOLUTION_LOG2` in `lib.rs`); numbers
below have been updated accordingly.
**Scope:** `floppier-client-v2` firmware (`FloppyDrive` step generation, `SetChannelState` handling), `floppier-proto` (`ParallelMode`).

## 1. The idea

When a channel is associated with multiple drives, all engaged drives currently
play the *exact same* step frequency. Because every drive's step generator runs
off the same 16µs tick counter with identical integer periods, the drives are
digitally phase-locked: N drives on one note sum into "one slightly louder
drive," not a fuller sound.

Unison detune is the classic synthesizer fix (the "supersaw" trick): offset each
voice's frequency by a few *cents* (1 cent = 1/100 semitone, a frequency ratio
of `2^(1/1200)`). The voices drift in and out of phase at the difference
frequency, producing slow beating that the ear reads as width and thickness
rather than as out-of-tuneness.

Useful properties for this instrument specifically:

- It composes with the existing velocity → engaged-drive-count mapping: soft
  notes play one pure voice, loud notes bloom into a wide detuned ensemble.
- Detuned drives stop stepping on the same tick, which decorrelates the
  currently-synchronized coil current spikes on the 5V rail (all drives latch
  off the same shift register RCLK edge today). Worst-case supply transient
  drops roughly in proportion to the number of engaged drives.
- It also decorrelates mechanical resonance excitation across the stack.

Typical musical parameters:

- Spread of **±5 to ±15 cents** across the ensemble; ±7¢ is a good default for
  a two-drive pair.
- **Symmetric around zero** so the pitch center of the ensemble stays true.
- **Constant cents, not constant Hz.** Beat rate then scales with pitch
  (at A4, a 14¢ gap between extremes beats at ~3.6Hz), which is how every
  chorus/unison patch behaves and what ears expect.
- Assign offsets center-out as velocity engages more drives:
  1 drive → `0¢`; 2 → `±7¢`; 3 → `0, ±9¢`; 4 → `±5, ±13¢`; …

## 2. Why the original implementation couldn't do this

The original `FloppyDrive::tick` counted an integer number of ticks per half
period (`Note::half_ticks()`, since removed). The smallest possible frequency
change was therefore ±1 tick on the half period, and the musical size of that
step depended wildly on the note (values below at the former 20µs resolution):

| Note | period (µs) | half period (ticks) | ±1 tick in cents |
|------|-------------|---------------------|------------------|
| C2   | 15289       | 382                 | ~4.5¢            |
| A4   | 2272        | 56                  | ~31¢             |
| C6   | 955         | 23                  | ~74¢             |

Chorus detune wants 5–15¢ everywhere. Above roughly C3 the integer-tick grid
cannot express it: the available offsets are 0¢ or "audibly sour." A usable
implementation needs sub-tick period resolution.

## 3. Technique: DDS phase accumulator per drive

Replace the integer half-period counter with a classic direct digital synthesis
(DDS) phase accumulator — the same structure used by NCOs and wavetable synths.

Per drive:

```text
acc:       u32     // phase accumulator
phase_inc: u32     // added every 16µs tick; proportional to frequency
```

Every tick:

```rust
acc = acc.wrapping_add(phase_inc);
let step_level = (acc >> 31) != 0;          // MSB = square wave, 50% duty free
if step_level != current_state {
    self.toggle_step(allow_movement);        // position/direction logic unchanged
}
```

- One full accumulator wrap = one full step-signal period, so
  `phase_inc = f × 2^32 / F_TICK` with `F_TICK = 1 / TIMER_RESOLUTION_US
  = 62.5 kHz`. Because the resolution is a power of two, the table derivation
  from the period table is a pure shift-divide:
  `phase_inc = (1 << (32 + TIMER_RESOLUTION_LOG2)) / period_us`.
  Example: A4 (2272µs table period) → `phase_inc = 2^36 / 2272 = 30_246_248`.
- **Frequency resolution is `F_TICK / 2^32` ≈ 14.6 µHz** — effectively
  continuous. Sub-cent detune is trivial at every pitch.
- Individual edges still land on 16µs tick boundaries, so each edge carries up
  to ±16µs of jitter, but the *average* frequency is exact because the
  accumulator carries the remainder across cycles. On a mechanism this noisy
  the jitter is inaudible (it is the same dithering trick used by 1-bit audio).

### Detune becomes a single multiply at note-on

```rust
// Q16 factors, precomputed: round(65536 * 2^(cents/1200))
const DETUNE_FACTORS: ... // e.g. 0¢→65536, +7¢→65802, −7¢→65271, ...

phase_inc = ((base_inc as u64 * factor_q16 as u64) >> 16) as u32;
```

This happens once per note-on, not per tick. Pitch bend (the existing
`SetChannelPitchBend` todo) and future vibrato are the *same* operation — a
multiplier on `phase_inc` — so this refactor builds the machinery for all three
features at once.

### Interactions with existing invariants

These details matter; they come out of the direction-timing analysis of the
current firmware and must be preserved:

1. **Position/state parity invariant.** `current_position` and `current_state`
   must change in lockstep (their shared parity is what guarantees direction
   reversals land on the /STEP *asserting* edge, giving the DIR pin its setup
   time before the executing trailing edge). With DDS, the step level is
   derived from the accumulator MSB instead of being toggled directly — so the
   implementation must call `toggle_step` exactly once per MSB flip, and
   note-on must initialize the accumulator to match the persisted line level:
   `acc = if current_state { 0x8000_0000 } else { 0 }`. This also preserves the
   current (desirable) behavior that a note change *lengthens* the in-flight
   half cycle rather than emitting a runt pulse.
2. **Minimum half period of 4 ticks.** Half periods of 3 ticks make the DIR pin
   change land on the same shift-register latch as the executing step edge — a
   setup-time race at direction reversals. Clamp
   `phase_inc ≤ 2^29` (half period ≥ 4 ticks, i.e. f ≤ 7812.5 Hz), which at
   the 16µs resolution excludes only B8 and retires the race entirely
   (implemented as `MAX_PHASE_INC` in `note.rs`, applied at table build time).
   When detune lands, apply the clamp *after* the detune multiply so a
   downward-detuned high note can't slip under the floor.
3. **Direction-delay logic is untouched.** `current_direction_tick` counts
   ticks, not periods, and keeps working as-is.

### What changes where

| Area | Change |
|------|--------|
| `floppy_drive/note.rs` | **Done.** `NOTE_TO_PHASE_INC_TABLE` built by a `const fn` loop from the period table; over-ceiling notes zeroed; compile-time asserts validate the table. |
| `floppy_drive/mod.rs` | **Done** (single voice). `FloppyDrive` has `phase_acc`/`phase_inc`; `set_note` caches the increment (the detune factor multiplies in here later); `tick` uses the accumulator. |
| `tasks/step.rs` | Pending: `SetChannelState` assigns detune offsets center-out to the engaged drives of the channel. |
| `floppier-proto` | `ParallelMode` gains a variant, e.g. `Unison { spread_cents: u8 }`, so the host can enable/tune the effect per session. |
| Host (`floppier-server`) | Expose spread configuration; no timing changes needed. |

Per-tick cost: one 32-bit add, one shift, one compare per drive — a few cycles
each on top of the existing logic. The 64-bit multiply for the detune factor
(needed because Cortex-M0+ has no `UMULL`; it compiles to a ~30-cycle helper)
runs only at note-on, never in the tick path.

## 4. Exploiting RP2040 hardware

Roughly in order of payoff:

### 4.1 Nothing — the plain implementation already fits (do this first)

Budget check: 16µs tick at 125 MHz ≈ 2000 cycles. Eight drives × (~tens of
cycles of accumulator + drive-state logic) plus the PIO FIFO pushes is a few
hundred cycles. The DDS refactor needs no acceleration to ship. The options
below are for headroom, jitter elimination, or the pitch-bend follow-on.

### 4.2 SIO hardware divider — phase_inc from arbitrary periods

Converting a period to an increment needs a division (`2^32 × 20 / period_us`).
For the fixed note table this is const-evaluated at compile time, but
continuous pitch bend may want runtime conversion. The SIO hardware divider
gives a 32-bit divide in 8 cycles (and `embassy-rp`/the `cortex-m-rt` intrinsics
route `/` through it automatically). Alternatively, avoid division entirely by
doing bend as a multiplier on `phase_inc` (bend is a ratio, so this is the
natural formulation anyway).

### 4.3 SIO interpolator — pitch-bend/portamento glide

`INTERP0` in blend mode computes `base0 + (base1 − base0) × frac8` in ~2 cycles
— exactly the linear interpolation needed to glide `phase_inc` smoothly between
two values during a pitch bend or an artistic attack-slide, without a multiply
in the tick path. Each core has its own interpolator pair, and the step ISR
already owns core 1, so lane state can be left configured permanently. This is
a micro-optimization today but is the natural home for the bend implementation.

### 4.4 PIO + DMA frame streaming — eliminate the timer ISR entirely (bigger rework)

The shift register is already PIO-driven. The larger architectural option is to
make the *timing* hardware-owned too:

- Clock a PIO state machine so it emits one 64-bit shift-register frame
  (8 drive-state bytes + RCLK latch) every 16µs, paced by the PIO clock
  divider instead of `TIMER_IRQ_1`.
- Feed it from a DMA channel reading a ring of precomputed frames
  (two ping-pong buffers, DMA channels chained to each other).
- The CPU's job changes from "hit a hard 16µs deadline in a P0 interrupt" to
  "refill a buffer of N frames sometime in the next N×16µs" — e.g. 16-frame
  buffers give a lazy 256µs deadline while output cadence stays *exactly*
  16µs, jitter-free, forever.

What this buys:

- Retires the alarm re-arm/overrun edge cases in `TIMER_IRQ_1` (missed-alarm
  detection, forced-interrupt fallback) — the failure mode no longer exists.
- Perfectly uniform latch timing regardless of what else the firmware does.
- Batch generation is cache/pipeline-friendlier than 50k interrupts/sec.

Costs, stated honestly:

- Note-on latency becomes "up to one buffer" (≤256µs with 16-frame buffers —
  inaudible; MIDI-over-CAN jitter is already larger).
- The TRK0 introspection design gets more complex: gate-bit rotation is baked
  into frames ahead of time, so attributing a GPIO sample to the drive being
  gated requires reading the DMA channel's `transfer_count` to know which frame
  is currently at the pins. Doable, but bookkeeping the ISR design gets for
  free.
- Command handling must edit/regenerate the in-flight buffer or accept the
  latency; the current "disable IRQ, mutate, re-enable" concurrency model is
  replaced by buffer ownership.

Recommendation: keep the timer-ISR design until note density or added per-tick
work (16+ drives per controller, envelopes, TRK0 bookkeeping) pressures the
16µs budget; the DDS refactor is deliberately independent of this choice.

### 4.5 Core split (already in place)

Step execution already owns core 1 with the CAN/host stack elsewhere; the DDS
work adds no cross-core traffic. Detune factors ride along the existing
`StepperCommand` channel.

## 5. Suggested starting parameters

- Default spread: ±7¢ for pairs, widening with engaged count via the center-out
  table above; make the full-ensemble spread (`spread_cents`) host-configurable
  from 0 (off) to ~20.
- Keep one voice at exactly 0¢ whenever the engaged count is odd, so a lead
  line always contains a true-pitch anchor.
- Consider octave layering (one drive of a large group at −1200¢, i.e. a real
  octave, not detune) as a complementary "fuller" mode — it stacks with detune
  and is a one-line addition once offsets are per-drive multipliers.

## 6. Validation plan

- Bench: two drives, same note, spread 0¢ vs ±7¢ — audible A/B, plus a scope on
  both /STEP lines to confirm the beat period matches
  `1 / (f × (2^(Δcents/1200) − 1))`.
- Confirm the `phase_inc` clamp: command a top-range note with maximum downward
  detune and verify the emitted half period never drops below 4 ticks.
- Regression: single-drive playback should be bit-identical in average
  frequency to the current table (the DDS average is *more* accurate than the
  truncated integer table; expect tiny pitch corrections, not regressions).
- Rail check: scope the 5V bus with 8 drives on one detuned chord and compare
  transient amplitude against the current phase-locked behavior.
