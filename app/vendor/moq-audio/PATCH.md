# vid's patch to moq-audio 0.22.11

moq-audio 0.22.11 from crates.io (upstream commit `ce11c2e`, `rs/moq-audio`),
MIT OR Apache-2.0, vendored unchanged in its own commit. The published package
carries no licence files, so that commit adds upstream's `LICENSE-MIT` and
`LICENSE-APACHE` from the repository root. `Cargo.toml` is the published
(normalised) one, untouched.

The patch is three changes, each its own commit and each exactly the diff
offered upstream as its own pull request (upstream may take one and not the
others). No vid names in any. Each adds its line to `CHANGELOG.md`. The third
is for tests only and is off in the app's own build.

## 1. The speaker opens at the rate the device is running at (macOS)

`src/playback/device.rs`.

**The fault.** With Bluetooth earbuds as the speaker, opening the earbuds' own
microphone (ours or any other app's) switches the headset to its hands-free
profile, held at a call rate such as 16 kHz. The playback driver sees the
stream invalidated ("audio output lost") and reopens, and every reopen fails
with `cannot open output stream: Sample rate update timed out` for as long as
the microphone stays open. Whoever turns on an earbud microphone in a call
stops hearing the call. Observed on the 0.1 stack with `moq_audio=debug`.

**The cause** (read, cpal 0.18.2 `src/host/coreaudio/macos/device.rs`):
`supported_output_configs` lists the device's available nominal rates, which a
headset in hands-free mode still reports as including 44.1 kHz;
`negotiate` prefers 48 then 44.1 kHz (`RATES`), so it asks for 44.1; opening a
stream at a rate other than the nominal one makes cpal set the device's
nominal rate and wait up to a second for the change (`set_sample_rate`), which
a headset held at its call rate never makes, and it gives up with
`DeviceNotAvailable`. 0.22.4's `negotiate` has the same shape as 0.1's, so the
same failure is expected (inferred: not reproduced on 0.22).

**The change.** `negotiate` reads the rate the device is running at
(`default_output_config().sample_rate()`, which cpal reads from the device's
live stream format on macOS) and `choose`, `preference` and `preferred_rate`
rank it ahead of `RATES`, after the channel count. The stream then opens at
what the device already runs, and cpal changes nothing on it. A running rate no
configuration covers is ignored. macOS only: elsewhere the default is the
host's or sound server's suggestion, not the device's state.

The rest of playback takes the device's rate as given (read in 0.22.4: the
mixer is built at the stream's rate, `playback/driver.rs:784-809`, and the echo
reference is resampled from it to 48 kHz, `aec.rs`'s `channel`). When the
microphone closes and the headset returns to its music rate, cpal reports
`StreamInvalidated`, the driver rebuilds (`playback/driver.rs:981-984`), and the
reopen finds the music rate running (read in cpal and the driver). On 0.1,
with earbuds in real calls, the output reopened at 16 kHz mono within tens of
milliseconds of the microphone opening and at 44.1 kHz stereo after it closed
(observed); not yet seen on a headset on 0.22.

**Tests:** `the_rate_the_device_is_running_at_beats_the_ones_we_prefer`,
`the_running_rate_is_taken_from_inside_a_range`,
`a_running_rate_nothing_covers_changes_nothing`,
`the_running_rate_does_not_outrank_the_channel_count`; the existing ones pass
`None` and keep their meaning.

## 2. Echo canceller statistics on the device path

`src/aec.rs`.

**Why.** vid logs the canceller's own measurements every few seconds (ERLE,
ERL, its delay estimate) so a call with echo says whose machine fails to
cancel. 0.22.11 still has them only on the standalone `aec::Processor::statistics`;
the processor behind a device's `aec::Control` is private, and `Control` offers
only `set_enabled`/`enabled`.

**The change.** `aec::Control::statistics() -> Option<aec::Stats>`: the
latest figures for the attached microphone, `None` until a buffer has been
processed, while cancellation is off, and once the microphone detaches.

**The one subtlety.** The microphone callback takes the canceller's lock with
`try_lock` and, losing that race, passes its buffer through uncancelled and
resets. A reader locking the processor would therefore leak echo. Instead the
callback copies the figures into a slot of their own after each buffer, with
`try_lock` again (a reader mid-read costs one skipped copy, never a wait), and
`statistics` reads that slot. `Stats` is plain numbers, so nothing allocates
on the audio thread.

**Tests:** `statistics_follow_the_attached_microphone`,
`statistics_never_contend_with_the_callback`.

## 3. A capture source fed from memory, for tests (`memory` feature)

`Cargo.toml` (a `memory` feature, implying `capture`) and `src/capture.rs`.

**Why.** An app that owns a capture (when it opens one, what it does with its
consumers, what reaches the published track) cannot test that without an
audio device: the crate's own in-memory stream (`Stream::Test`,
`test_source`) is `cfg(test)`, and a `capture::Consumer` can only come from a
`capture::Producer`. vid's microphone owner is tested through this, with
generated samples through the real fan-out, `encode::publish_capture` and its
encoder.

**The change.** `capture::Producer::memory(sample_rate, channels)` returns a
producer whose stream is a queue, and a `capture::Memory` handle that feeds
it: `push` a buffer (stamped as captured when pushed, as a host with no
capture time stamps a buffer when it receives it, so `set_muted` judges it
as it judges a device's), `fail` with an error as a device does, `stop`, and `is_open`, which
says whether the producer (or its `run` future) still exists, which is what
closes a real device. Everything after the stream is the same code as a
microphone's. Behind the `memory` feature, so no build gets it unless it asks:
vid enables it in `[dev-dependencies]` only.

**Tests:** none in the crate; vid's `net::microphone` tests use it.

## What went from the 0.1 patch, and why

- The echo fix (the canceller never received the speaker signal) is upstream:
  `reference.start()` on every callback, with its test
  `a_resampled_tap_starts_flowing`.
- The reference-frame counter (`reference_activity`) existed to find that
  bug, and is not carried.
- The encoder tap and the hush are replaced by 0.22's capture model (a
  `capture::Producer` with a consumer per destination, and closing the device
  by dropping it), which the app's microphone owner builds on.

## Tested

- Change 3 is exercised by vid's `net::microphone` tests (with
  `--features memory` through its dev-dependency).
- On 0.22.11, from a copy of this folder outside the workspace: the crate's
  `aec::` and `playback::device` unit tests (43 passed, 1 ignored:
  `taps_a_real_output_device`, which needs an output device), and its
  `capture` tests with `memory` on (85 passed, 1 ignored, and
  `encode::capture::tests::stats_count_buffers_losses_and_only_written_packets`
  failed when run beside the others and passed alone, the same on the
  pristine crate, so not this patch). The published package omits
  dev-dependencies that upstream gives by path (`kio`'s `sim` feature,
  `moq-hls`, `swole`) and the jitter corpus files some modules' tests read,
  so the copy adds the first three from crates.io and empty stand-ins for
  the corpus. Its other tests were not run.
- Neither change has been seen on a real device on 0.22.

## Dropping it

When a release carries a change (or another public way to the same), drop its
part: re-vendor without it, or, once all are upstream, delete this folder and
the `[patch.crates-io]` entry in `app/Cargo.toml` and relax the `=0.22.11` pin
to the minor version. Until then every moq-audio bump means re-vendoring the
new version and re-applying the three commits' diffs.

## Rebased from 0.22.4

- Change 1 applied unchanged: `playback/device.rs` is identical in 0.22.4
  and 0.22.11.
- Change 2: `Attachment::process` now returns the capture delay the
  canceller adds, so the copy of the figures sits between the canceller and
  that return (a three-line conflict).
- Change 3 was redone by hand: `Samples` now carries its capture instant and
  the samples lost before it, `Producer::from_stream` takes channel
  selection and filters (none here), and the capture futures are asserted
  `Send` on every backend, macOS included.
