# Pitch Bend

**Status:** plan — not yet implemented (`SetChannelPitchBend` is currently a
`defmt::todo!()` in `tasks/step.rs`).
**Depends on:** the DDS phase-accumulator step generation (implemented — see
`docs/unison-detune.md` §3). Portamento (receiver-side note-to-note glide,
MIDI CC 5/65) is explicitly **out of scope** here; if it is ever wanted it is a
separate, explicitly-enabled feature — not something bend messages get for free.

## 1. Semantics (what MIDI specifies)

- A bend message carries an **absolute position**, not a gesture: 14-bit,
  0–16383 with center 8192 (our proto's `value: i16` maps to −8192..8191,
  center 0). The receiver is expected to track the stream literally — a slow
  slide arrives as many small steps, a record scratch as one big jump. The
  temporal shape lives in the message stream, which the sender owns.
- **Bend range is not in the message.** The value spans ±range, where range
  defaults to ±2 semitones (GM convention) and is configured out-of-band
  (MIDI RPN 0, "pitch bend sensitivity"). The firmware therefore needs the
  range as configurable per-channel state; the host is responsible for
  translating RPN 0 if it honors it from MIDI files.
- Bend is **channel state**: it applies to currently sounding notes *and* to
  subsequent note-ons on that channel (a note started while bent starts bent),
  and it is not cleared by note-off. Only the host clears it (by sending
  center, per MIDI's reset-all-controllers behavior).

## 2. Firmware design

### Bend as a Q16 ratio

A bend is a frequency *ratio*, independent of the note:

```text
cents  = (value / 8192) × range_semitones × 100
factor = 2^(cents / 1200)        (Q16 fixed point, 65536 = 1.0)
effective_phase_inc = (base_phase_inc × factor) >> 16
```

This is the same multiplier slot the unison-detune plan uses; the factors
compose by multiplication (`base × bend × detune`), and `MAX_PHASE_INC` is
clamped **after all multipliers** (the 4-tick half-period floor is a hardware
DIR-setup invariant, never negotiable by any feature).

No runtime `exp2` is needed: a const LUT of Q16 factors over ±2 octaves in
25-cent steps (193 × u32 ≈ 772 B of flash) plus linear interpolation gives a
worst-case error of ~0.05¢ — far below audibility. Build it with a `const fn`
loop like the phase-increment table. (Const-evaluable `exp2` isn't available;
generate the table from a fixed-point `2^x` approximation in the `const fn`, and
pin a few entries with compile-time asserts: 0¢ → 65536, +1200¢ → 131072,
−1200¢ → 32768.)

### State model

- **Per channel** (in `StepExecutor`): `bend_target_factor: [u32; 16]`,
  `bend_range_semitones: [u8; 16]`. Written by commands; read at note-on and by
  the slew engine.
- **Per drive** (in `FloppyDrive`): `base_phase_inc` (from the note table,
  unbent) and the `current` bend factor actually applied. Kept per drive
  because the slew engine advances each drive's factor independently, and
  because detune will later make the effective increment per-drive anyway.
- `SetChannelPitchBend` computes the target factor once (LUT lookup), stores it
  for the channel, and updates the target for every drive associated with that
  channel (same mask walk as `SetChannelState`).
- `set_note` seeds the drive's factor from its channel's **target** directly
  (no slew on note-on — the note simply starts at the current bend position).

Changing `phase_inc` mid-period is inherently safe with the DDS scheme: the
accumulator is continuous, the output level doesn't change, the in-flight half
period just morphs — no runt pulses, and the position/state parity invariant is
untouched since `toggle_step` still fires exactly once per MSB flip.

### Default behavior: literal tracking

With smoothing disabled (the default), a received bend applies on the next
control update — no shaping. Rationale: the firmware cannot distinguish "big
jump = intentional scratch" from "big jump = decimated fast slide," so any
always-on smoothing would smear scratches. Raw 14-bit steps are ~0.05¢ at the
default range; staircase artifacts only appear if the host decimates the
stream, which is what the configurable slew below is for.

## 3. Host-configurable slew (receiver-side smoothing)

**Disabled by default.** Intended for hosts that decimate dense bend curves to
save CAN bandwidth (e.g. a DAW slide thinned to 50 msg/s arrives as steps of
tens of cents — an audible zipper).

### Unit: microseconds per semitone (`u32`, `0` = disabled)

This is a **rate limit** (maximum pitch velocity), i.e. time-per-distance:
gliding one semitone takes `us_per_semitone`, and a jump of N semitones takes
N × that. Reciprocal view: `10_000 µs/semi` = 100 semitones/s.

Why rate-limit rather than the other candidate units:

- *vs fixed time-per-transition (ms per message):* a rate limit chains
  consecutive decimated steps into one continuous constant-slope ramp —
  exactly reconstructing the linear slide the sender decimated. Fixed-time
  restarts the glide at every message, leaving slope discontinuities.
- *vs cents-per-second:* identical information (reciprocal); µs/semitone is
  chosen because "how long to glide one semitone" is the more intuitive knob
  and the integer range is convenient. Either would work.

Tuning intuition for the host: set the rate slightly faster than the fastest
musical slide in the material (typical useful range ~2 000–50 000 µs/semitone,
i.e. 20–500 semitones/s). A 2-semitone scratch at 10 000 µs/semi completes in
20 ms — still perceptually instantaneous — while 40¢ decimation steps are fully
smoothed. Values slower than the material's real slide rate make the pitch lag
the stream; that is the host's tradeoff to make, which is why this is host
configuration and not a firmware constant.

### Slew engine

- Runs at a **control rate**, not per tick: every 16 ticks (256 µs at the 16 µs
  resolution), walk the 8 drives and advance `current` toward `target`.
- Advance in **equal cents per update** (multiply by a constant Q16 step
  factor), not equal Hz — linear-in-`phase_inc` glides audibly accelerate over
  spans beyond a semitone or two. The per-update step factor is derived once,
  at `SetBendSlew` time: `step_cents = 100 × control_period_us /
  us_per_semitone`, then one LUT lookup. Per-update work is one 32×32 Q16
  multiply per bending drive (a ~30-cycle helper on the M0+, since it has no
  `UMULL`) — negligible at 256 µs intervals, and zero when `current == target`.
- Terminate exactly on the target (clamp, no overshoot / no ringing); a new
  message simply retargets mid-glide.
- If the control-rate divisor or timer resolution changes later, the µs-based
  wire unit is unaffected — only the config-time conversion changes (same
  resolution-independence argument as `TIMER_RESOLUTION_LOG2`, `lib.rs`).

## 4. Protocol additions (`floppier-proto`)

| Command | Payload | Notes |
|---------|---------|-------|
| `SetChannelPitchBend` | `channel: u8, value: i16` | Exists (todo). −8192..8191, center 0. |
| `SetPitchBendRange` | `channel: u8, semitones: u8` | Default 2. Host translates RPN 0 if desired. |
| `SetBendSlew` | `us_per_semitone: u32` | Global, 0 = disabled (default). Per-channel granularity deliberately deferred until a use case exists. |

Lifecycle: `ResetDrives` (a hard re-home) resets bend state to center and slew
targets to unity; `Halt` leaves bend state alone (matching MIDI, where bend
survives silence and only the host recenters it).

## 5. Validation

1. Compile-time: LUT asserts (§2) pass; build succeeds.
2. Scope a bending drive's /STEP: a full-range slide should show the half
   period sweeping smoothly with no runt pulses; verify the period never drops
   below 4 ticks with a max upward bend on the highest playable note
   (exercises the post-multiplier clamp).
3. Host script A/B: send a 2-octave slide at full message rate, then decimated
   to 50 msg/s with slew off (expect zipper) and with `10_000 µs/semi` slew
   (expect smooth); send a scratch jump with the same slew and confirm it still
   reads as instantaneous.
4. Bend + note-on ordering: bend a channel, then start a note — it must start
   at the bent pitch with no glide.
