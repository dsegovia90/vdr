# vid's patch to moq-video 0.1.21

The crate as published on crates.io (MIT OR Apache-2.0, see `Cargo.toml`),
vendored unchanged in its own commit. Every change is in
`src/capture/pipewire.rs` or `src/capture/mod.rs` and marked `vid patch`, so
the diff against that commit is the whole patch. There are two: the DMA-BUF
chunk size (below) and forgetting the screen grant (at the end).

## The bug: Wayland screen share never starts on Hyprland

**Symptom.** Click Share on Hyprland (seen on Omarchy, 4K screen) and the log
repeats, forever, with no frame ever sent:

```
WARN moq_video::capture::pipewire: DMA-BUF chunk does not contain a complete frame required=33177600 available=9
```

**Cause.** A compositor cannot always know a DMA-BUF's byte size, and
xdg-desktop-portal-hyprland says so in its own source
(`src/portals/Screencopy.cpp`, master):

```cpp
spaData[plane].maxsize     = PBUFFER->size[plane];   // 0 for DMA-BUF
spaData[plane].chunk->size = PBUFFER->size[plane];
...
// clients have implemented to check chunk->size if the buffer is valid instead
// of using the flags. Until they are patched we should use some arbitrary value.
if (PBUFFER->isDMABUF && spaData[plane].chunk->size == 0) {
    spaData[plane].chunk->size = 9; // This was choosen by a fair d20.
}
```

It marks a bad frame with `SPA_CHUNK_FLAG_CORRUPTED` instead. moq-video's
process callback required `chunk.size >= frame size` for every DMA-BUF
(`dma_buf_chunk_contains`), so 9 bytes against a 33 MB frame dropped them all.

## The patch

For a DMA-BUF the chunk size is advisory. `dma_buf_chunk_contains` became
`dma_buf_maxsize_contains(required, maxsize)`: a frame is rejected here only
when the producer states a nonzero `maxsize` and the frame does not fit it.
The real checks are unchanged: `chunk_kind` (CORRUPTED and EMPTY flags) before
it, and the fd's own allocation size (`dma_buf_allocation_size`, `SEEK_END`)
after it. The chunk size is not used to read a DMA-BUF frame (the import and
the CPU download go by the layout, the offset and that allocation size), so a
placeholder cannot truncate anything. The warning now names the bound that
failed (`maxsize`).

## Verified

Unit tests beside upstream's in `pipewire.rs`: Hyprland's shape (`size` 9,
`maxsize` 0, 4K BGRx `required` 33177600) is accepted, a CORRUPTED chunk is
still rejected, and a real `maxsize` smaller than the frame still rejects it.
Run on Linux with `--features pipewire`; the Linux package builds with it.
Not yet seen working on a Hyprland machine.

## Leaving

Not fixed upstream as of 0.1.23 (2026-11-11): `pipewire.rs` is byte-identical
in 0.1.21, 0.1.22 and 0.1.23. Report it (moq-dev/moq, `rs/moq-video`) with the
xdph source as the reference:
<https://github.com/hyprwm/xdg-desktop-portal-hyprland/blob/master/src/portals/Screencopy.cpp>.
Drop the vendored copy and the `[patch.crates-io]` entry in `app/Cargo.toml`
once a release carries a fix.

## Second patch: a person cannot pick another screen on Wayland

**Symptom (reported, not reproduced here).** On Wayland, someone who stops
sharing and presses Share again cannot choose a different screen.

**Cause (read in the source; inferred for the reporter's machine).**
`pipewire::open` keeps the portal's restore token in a process-wide
`RESTORE_TOKEN`, asks with `PersistMode::Application`, and replays the token on
every open. That exists for `publish_capture`, which closes the capture while
nobody watches and reopens it on demand without a dialog. The token is
forgotten only when the compositor ends the stream; our own teardown never
reaches that path. The ScreenCast portal's spec says a restore token is single
use and the Start response carries a new one, so the chain never breaks:
every later open restores the same screen with no picker, for the life of the
process. xdg-desktop-portal-hyprland issues a token only when the selection
allows one (`SELECTION.allowToken`, from its picker), and a restored selection
sets `allowToken` again (read in `src/portals/Screencopy.cpp`, master), so on
Hyprland this happens once a token has been allowed.

**The patch.** `capture::forget_screen_grant()` (in `mod.rs`, public on every
platform, a no-op without the `pipewire` feature) calls
`pipewire::forget_grant()`, which clears `RESTORE_TOKEN`. vid calls it before
an open a person asked for, and not before reopening the same screen in the
middle of a share. Upstream's own `publish_capture` never calls it, so its
behaviour is unchanged.

**Leaving.** Upstream could take the choice in `Config` instead of a global;
until a release offers some way to ask afresh, keep this.

