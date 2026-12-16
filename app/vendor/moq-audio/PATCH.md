# vid's patch to moq-audio 0.1.21

The crate as published on crates.io (MIT OR Apache-2.0, see `Cargo.toml`),
vendored unchanged in its own commit. Every change is in `src/aec.rs`,
`src/capture.rs`, `src/capture/buffer.rs`, `src/encode/capture.rs`,
`src/encode/mod.rs` and `src/playback/device.rs`, and marked `vid patch`, so
the diff against that commit is the whole patch.

**Moved from 0.0.22 to 0.1.21 on 2026-11-06.** Upstream renamed `Canceller`
to `Control` (with a crate-private `Attachment` for the microphone side); the
patch moved with it unchanged in substance.

## 1. The echo fix: the canceller never received what the speakers played

**The bug.** The mixer pushes everything it plays into the canceller's
reference channel (`playback/mixer.rs`). That channel is a `fixed-resample`
`resampling_channel`, which **discards every push until its consumer has read
once** (`fixed-resample` 0.12 `channel.rs`: `push_interleaved` returns
`OutputNotReady` until `output_stream_ready`, which only
`read`/`read_interleaved` set). But the capture side only reads once a whole
10 ms frame is waiting (`aec.rs`, `while reference.available_frames() >=
REFERENCE_FRAME`), and `available_frames` does not set the flag.

So neither side ever moves. The canceller runs, but against silence, and
**passes the microphone through with the room's echo in it**, on every machine.
The playback test in `mixer.rs` (`discards_writes_until_the_device_reads`)
documents the same rule for the device side, where the device's callback does
read once; the reference side has no such first read.

**Measured in vid** (loopback, speakers on, someone talking), with the counter
from §2:

| | Reference frames reaching the canceller | Canceller state |
|---|---|---|
| before | **0 frames/s**, rms 0 | ERL −30 dB, ERLE 0.2 dB: AEC3's starting values, never updated in minutes |
| after | **100–102 frames/s** | delay estimate found (12 ms), ERL adapting (−30 → −23.6 dB) within a minute of speech |

**The fix.** Mark the consumer ready when the tap is (re)built
(`Reference::rebuild`), and again on every capture callback before checking
for frames, since a channel reset clears the flag.

**Still needed on 0.1.21: measured 2026-11-06.** A loopback built with §1
removed reported **0 speaker reference frames/s, rms 0** in every `[aec]` line,
and ERL frozen at −30 dB: the same deadlock as on 0.0.22. With §1 the same
loopback reads 100–101 frames/s and ERL adapts (−30 → −16 dB in 20 s). A unit
test that builds the tap, attaches a microphone, then pushes did *not* show the
bug (the channel's startup padding survived and unlocked it), so upstream's
tests can pass while the app is deaf. Report it with the app's numbers, not a
unit test.

## 2. Diagnostics

- **`Control::statistics() -> Option<AudioProcessingStats>`**: sonora's own
  measurements (ERLE, ERL, its delay, and more), refreshed about once a second.
  `aec::AudioProcessingStats` is re-exported, so callers need no direct
  dependency on sonora. In this configuration sonora fills ERLE, ERL and
  `delay_ms`. Its median/sd delay, residual-echo and divergence fields stay
  empty (no echo detector).
- **`Control::reference_activity() -> Option<(u32, f32)>`**: reference
  frames received over the last second, and their RMS. This is what found §1.

**The one subtlety.** The microphone callback holds the processor lock and uses
`try_lock`, and on contention it passes its buffer through **uncancelled**. So
reading these from another thread would leak about 10 ms of echo each time.
Instead the callback copies them into separate small slots once a second,
while it already holds the lock, again with `try_lock`. Everything copied is
plain numbers, so nothing allocates on the audio thread.

## 3. A tap on the samples the encoder is given

**What.** `encode::PublicationOptions::tap: Option<encode::Tap>`, a shared
`encode::SampleTap` with two calls:

- `samples(&[f32], sample_rate, channels)`, from `EncoderOutput::write`, with
  the very buffer `Publication::level` is measured on, just before it is
  encoded: after echo cancellation, noise suppression and gain, and after the
  driver's conversion to the published layout.
- `silence()`, wherever the level is set to zero (both `silence` functions):
  input closed, muted, waiting for a listener, failed, ended.

Both run on the driver's task, not the device's realtime callback. `None`,
the default, changes nothing.

**Why.** vid shows a talking dot on your own tile, and it should follow the
same rule as everyone else's: a voice detector on the audio, not loudness
alone. The crate gives out only the level, and the only other way to the
processed samples is to subscribe to our own track, which counts as a
listener and so keeps the microphone open whenever a call is up, even with
nobody listening.

**Buffer sizes are not fixed** at that point: one per device callback,
converted, cut to at most 4096 frames (`capture/buffer.rs`). The crate's
comments call 10 ms the common callback cadence; vid's side measures time
from the sample count rather than assume it.

**Leaving.** Not upstream in any form. Needs its own upstream PR, or another
way to the processed samples, before the vendored copy can go.

## 4. The speaker opens at the rate the device is running at (macOS)

**The bug.** With Bluetooth earbuds as the speaker, opening the earbuds' own
microphone drops the headset to call mode (16 kHz mono). The playback driver
logs "audio output lost", and then every reopen fails with `cannot open output
stream: Sample rate update timed out` for as long as the microphone stays
open; it recovers about 2 s after the microphone closes. So whoever turns on
an earbud microphone in a call stops hearing the call.

**Observed** in vid's log with `moq_audio=debug`, on macOS with Bluetooth
earbuds. **The cause is read, not observed:** cpal 0.18.2
(`src/host/coreaudio/macos/device.rs`) lists the device's available nominal
rates in `supported_output_configs`, and the headset still lists 44.1 kHz
while in call mode. `negotiate` prefers 48 or 44.1 kHz, so it asks for 44.1;
cpal's `set_sample_rate` then sets the device's clock and waits for the
change, which a headset held in call mode never makes, and gives up with
`DeviceNotAvailable`.

**The fix.** `negotiate` reads the rate the device is running at
(`default_output_config().sample_rate()`) and `choose`, `preference` and
`preferred_rate` rank it ahead of `RATES`, after the channel count, so the
stream opens at what the device already runs and cpal changes nothing on it.
A running rate no configuration covers is ignored. The mixer, the sinks'
resamplers and the canceller's reference all take the device rate as given
and resample to and from it, and mono output is remixed to the reference's
stereo (read in `playback/driver.rs`, `playback/mixer.rs`, `aec.rs`); a call
in call mode is played at 16 kHz, as the headset plays it anyway. When the
microphone closes and the headset returns to its music rate, cpal's listener
on the nominal rate reports `StreamInvalidated`, the driver rebuilds, and the
reopen finds the music rate running (read in cpal's `macos/mod.rs`, not seen
yet). Three tests in `device.rs` cover the order.

**macOS only**, because only there is the default config the device's live
state: cpal reads it from the device's current stream format. On other hosts
the default is a choice of cpal's or the sound server's, not a reason to
prefer one rate, so they keep the order they had.

**Leaving.** Not upstream (not in the local checkout of moq's `main`, dated
2026-09-02; later `main` not checked). Should be reported upstream, with the
log lines above, and could go as a small PR on `negotiate`.

## 5. A hush: the microphone stays open and nothing is published

**What.** `encode::Publication::hush(bool)` (and `is_hushed`), backed by an
`Arc<AtomicBool>` the publication creates and hands to every stream it opens
through a crate-private `capture::Config::hush`. While it is set:

- the driver drops every buffer it reads, before the converter, the level,
  the tap and the encoder (`Supervisor::run`, through `Output::hushed`). The
  first dropped buffer does what a stop does short of closing the device:
  the level goes to zero, the tap hears `silence`, the epoch is reset (a
  half-built Opus frame and the resampler's tail are dropped) and the
  converter is reset. Nothing is written to the track, not even silence, so
  the wire is what it is after a stop.
- the microphone callback (`capture::buffer::Writer::write`) hands on zeros,
  after the echo canceller has processed the real buffer, so the canceller
  keeps adapting to the room. Buffers still queued when the hush lifts were
  captured hushed, so they are silent. The canceller keeps up to a 10 ms
  frame of earlier input; the first callback after the hush lifts marks it
  discontinuous, which empties that FIFO before the new buffer goes in, so
  nothing said while hushed comes out after it.

The hush is not a `Desired` revision: any revision ends the capture loop and
closes the device, the one thing this exists to avoid. It survives `stop`,
`start` and `replace`. Capture stays on demand: a hushed publication with no
listener still closes the device (vid holds one itself while the switch is
on). System audio has no callback, so there only the driver's drop applies.

**Why.** A Bluetooth headset switches to call mode (16 kHz mono) when its
microphone opens and back to music mode when it closes, a few seconds each
way (see §4). vid's mute was a
`stop`, so every mute and unmute flipped the headset. vid's "Keep the
microphone open while muted" switch hushes instead. The cost, which the
person chooses: call-quality sound for the whole call, and the system's
microphone indicator stays on while muted.

**Tests.** `a_hush_keeps_the_device_and_publishes_nothing`,
`a_replaced_input_stays_hushed` and `the_supervisor_drops_hushed_buffers` in
`encode/capture.rs`; `a_hushed_writer_hands_on_zeros` and
`lifting_the_hush_empties_the_canceller` in `capture/buffer.rs` (the last
fails with the canceller's reset taken out). Not run against a headset.

**Leaving.** Not upstream in any form. Upstream's answer would more likely be
a mute on the publication itself; until a release has one, this stays.

## Leaving

**§1 is fixed on upstream `main`, not in any release** (checked 2026-11-12).
moq commit 877d6fe27 (PR #6050, 2026-10-20) marks the reference consumer
ready on every capture callback, with the regression test
`a_resampled_tap_starts_flowing`; ac44f9277 (#6865) later replaced
fixed-resample with moq-audio's own `ring.rs`, which keeps the same gate and
the same fix. Every crates.io release through 0.1.23 (`origin/release`,
2026-11-11) still has the deadlock. The way out is a backport PR of that one
line plus its test to `release`, or waiting for a release cut from `main`,
whose API is breaking and would need a migration here. §2 is on neither.
Drop the vendored copy and the `[patch.crates-io]` entry in `app/Cargo.toml`
once a release carries §1; §2 then needs its own home or an upstream PR.
