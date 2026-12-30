# vdr — guide for coding agents (and the people driving them)

A peer-to-peer video calling app. Rust + Dioxus 0.7 on **dioxus-native**
(Blitz: Stylo for CSS, Vello for painting), with camera capture via `cameras`
and the network path via the `moq` stack (`moq-net`/`moq-mux`/`moq-video`/
`moq-audio`/`moq-tokio`) over iroh + MoQ. **No webview, no JavaScript engine.**

This file is the things that cost time when you do not know them. The user
guide is `README.md`, with its reference pages in `docs/`; the renderer's quirks are in `app/README.md` under
"Notes for future work". Read those bullets before touching layout or the
paint path.

---

## Contributing

- **Every change is a pull request against `master`.** CI runs
  `cargo clippy --all-targets -- -D warnings` and `cargo test` on Ubuntu 22.04
  and macOS, plus a licence check. Run `just check` before pushing.
- **Commits: one short lowercase line**, matching the history (`display names`,
  `stable id'ing`). Pull requests are squash-merged.
- **Say in the PR what you ran and what you did not.** Most of this app can
  only be judged by eye and ear, so a PR that changes behaviour ends with a
  hand-test checklist, ticked only for what a person actually tried. "Compiles
  and tests pass" is not "works": a crash on the first key press got through
  review and unit tests and was found in thirty seconds by hand.
- **Explain why in comments, not what.** Module docs here record the reason a
  thing is the way it is, especially when it looks wrong. Do not reference
  issue or ticket numbers in code comments.
- **Where a claim is inferred rather than observed, say so.** Read the
  dependency's source before stating how it behaves; that habit has changed the
  plan nearly every time.
- **A dependency change needs `just notices`** (regenerates
  `THIRD_PARTY_LICENSES`; CI fails if it is stale) and usually should not
  happen at all: see the pins below. Never run a bare `cargo update`.
- Releases: bump `version` in `app/Cargo.toml`, merge, push a `vX.Y.Z` tag.
  `.github/workflows/release.yml` builds both packages. See README, "Builds
  and releases".

### Running the app while testing, considerately

The person at the keyboard may be on a call. An instance you launch can open
their camera, play their microphone through their speakers, and take keyboard
focus.

- **Always `--ephemeral`** for a test instance: a throwaway identity and data
  folder under the system temp directory. Without it a second copy rotates the
  real app's log away and shares its settings.
- **`--profile <dir>`** instead, when a test must survive a restart (an
  instance that remembers its rooms, their hosts, and its own key): its own
  folder for settings, `rooms.json`, the log and the key (kept 0600 like the
  real one). It never uses the real data folder; one that names it, or names
  nothing, falls back to a throwaway folder. Like `--ephemeral`, such a run never
  updates itself, and `--ephemeral` wins if both are given.
- **`--camera-off`** unless the camera is what you are testing. A second app
  opening the camera can change its format under another app that is using it.
- **`--test-pattern`** when a test needs video but not the camera: generated
  frames (640x360, 30 fps, moving, with a frame counter) enter where a
  camera's do (the self-view slot and the encoder's tap), so everything after
  capture runs for real, and no camera is enumerated or opened. It says the
  camera is on, as a camera would; with `--camera-off` it starts off. Judge a
  run from `--stats`: `camera_sent_fps`/`camera_sent_kbps` on the sender's
  `"link": true` line, `fps` on each viewer's line for that peer.
- **`--loopback` plays the microphone back through the speakers.** Do not use
  it unasked.
- **`--no-audio`** opens neither the microphone nor the speaker. Use it for
  every test instance unless audio is what you are testing, and always when
  running several on one machine: each would otherwise take the microphone and
  play the others through the speakers.
- Do not send synthetic keystrokes or take screenshots of someone's screen
  without being asked. Build, run the unit tests, and hand the visual check to a
  person with a list of exactly what to look at.

---

## Operational facts that cost time otherwise

- **`just` lists the common commands** (`dev`, `loopback`, `local`, `relay`,
  `check`, `package`, …). Room URLs with tokens go in the gitignored `.env` as
  `VDR_ROOM`, never in the justfile or a commit.
- **Work from `app/`.** The binary is `vdr`.
- **Run the app with `dx`, not `cargo`.** `cargo run` builds and runs but comes
  up unstyled: `asset!` only resolves inside a dx bundle. `main.rs` logs an
  error at startup when this happens.

  ```sh
  dx serve --renderer native
  RUST_LOG=vdr=debug dx serve --renderer native   # per-stream fps, texture allocs
  dx serve --renderer native --args="--loopback"  # the `=` matters, see below
  ```

  **App flags go through `--args`, and the `=` is required.** `--args "--x"`
  fails with *unexpected argument*, because clap reads a value starting with
  `--` as another flag.

  **To script two instances, build with `dx` and run the binary from inside the
  bundle**:

  ```sh
  dx build --renderer native --release
  RUST_LOG=vdr=debug ./target/dx/vdr/release/macos/Vdr.app/Contents/MacOS/vdr --ephemeral --listen
  ```

  That path is styled *and* logs to stdout, which `dx serve` and a
  double-clicked `.app` each give only half of. Flags are passed directly here,
  no `--args`.

- **`cargo clippy` / `cargo test` need `app/assets/tailwind.css` to exist**,
  because `asset!` checks the file at compile time, and it is generated and
  gitignored. Any `dx` build creates it; on a fresh clone without one, run
  `just tailwind`.
- **Every build needs `cmake`** (Homebrew on macOS; the Xcode command-line
  tools do not have it; `linux-deps.sh` installs it on Linux): the speech
  runtime, `transcribe-cpp`, compiles transcribe.cpp and ggml from source.
  A cold build spends a minute or two on it.
- **`vdr --transcribe-file <wav> --transcribe-model <gguf>`** prints a
  recording's text and exits: no window, devices, settings or log file. 16 kHz
  WAV only (16-bit or float, any channels): `ffmpeg -i in -ar 16000 -ac 1
  out.wav`. It is the way to test the speech runtime without a call. Its
  stderr line names the backend (`MTL0` is the Mac's graphics chip) and the
  speed. `VDR_TEST_STT_MODEL=<gguf> cargo test -- --ignored a_real_model` runs
  the engine's test that needs a model.
- **`--transcribe <model id | path.gguf>`** (testing only) turns the call's
  transcription on from the start, whatever the Experimental tab's switch
  says, until that switch is touched: a model
  id must already be in the data folder's `models/` (`--model-fetch`), so an
  `--ephemeral` run takes a path to the file instead. Nothing it hears is
  logged; `RUST_LOG=vdr=debug` shows `[transcribe] a line from …` per line
  (who and how long, never the text), and turning off logs the counts.
  Peers are transcribed only where their audio is decoded, which is only
  with an output device: an instance with `--no-audio` transcribes nobody.
  And only while they are in the room we are in (the same subroom, or the
  main room while we are there): someone in another subroom is not, and a
  move drops the segment open at that moment, unsent.
  With an open microphone the model writes "Yeah." or "Okay." for a cough
  or a key (any clip of about a second gets a filler word). A line of one
  or two words from under two seconds of audio is dropped when the model's
  own confidence in its least sure token is under the floor;
  `RUST_LOG=vdr=debug` logs each short line's confidence and whether it was
  kept, never its text, and turning off logs how many were doubted. Padding
  such clips with quiet and a loudness floor were both measured and lose
  real short replies.
  Our own microphone is captured whenever we are unmuted in a call, with
  or without listeners (`net/microphone.rs`), so it is transcribed alone
  in a room; transcription needs nothing of its own. Muted is closed,
  unless the Profile tab's "Keep the microphone open while muted" is on
  (`--keep-mic-open` for a run): then muting mutes the publication in
  place (moq-audio's `Publication::set_muted`), one track across the mute:
  the device stays open, viewers read an end and play comfort noise or
  silence, and nothing captured while muted reaches the wire, the dot, the
  meter or the transcript; presence says off. The publication encodes
  whether or not anyone listens (`on_demand` off, which moq-audio 0.22.5
  made the default).
  The transcript panel's header has **Pause / Resume** while a model is
  loading or loaded: paused keeps the model, feeds it nothing (every tap
  drops its open segment) and is not saved.
  Our `transcribing` in presence, and the mark on our tile, mean "running
  now", so a pause turns both off and a resume back on; nothing new is said
  for a pause. Turning the switch off clears it.
- **The tool socket** (`tools/`; `docs/tool-socket.md`) is tested against a `--profile` instance, never an
  `--ephemeral` one, whose data folder is named by its process id and so
  unreachable from `vdr --follow`/`--post`. `--tools` (testing only) turns
  it on for the run, as `--transcribe` does transcription, until the
  Experimental tab's switch is touched:

  ```sh
  ./target/dx/vdr/release/macos/Vdr.app/Contents/MacOS/vdr --profile /tmp/vdr-t \
      --transcribe m.gguf --tools --no-audio --camera-off --relay http://localhost:4443/t
  vdr --follow --profile /tmp/vdr-t
  vdr --post 'hello' --as kepler --profile /tmp/vdr-t
  ```

  It is served only while transcription's status is not off (the rule that
  shows the panel's button), so with `--no-audio` there are no peers' lines
  to follow, only our own and posts. A post is refused outside a join
  (`Transcripts::in_join`, from Preparing to the end of the attempt), so
  loopback refuses every one.
- **Rooms (`--relay`) need a relay running.** `just relay` builds and runs the
  stock `moq-relay` from a checkout of [moq-dev/moq](https://github.com/moq-dev/moq)
  (the recipe expects it at `~/projects/demos/moq`; adjust to yours). It
  listens on 4443, self-signed, anonymous. Join with
  `--relay http://localhost:4443/<room>` (`http` fetches and pins the
  self-signed certificate; the path is the room), or `just local <room>`.
  That relay is whatever version the checkout is at, with the checkout's own
  `demo/relay/localhost.toml`, not the release the app is tested against
  (moq-relay 0.17.19 with `moq auth serve` from moq-cli 0.14.19). README,
  "Running your own relay", covers that pairing, certificates, tokens and
  iroh.
- **A refused token fails at once on moq-relay 0.17** (tens of
  milliseconds over `http(s)`; over iroh the app redials for a few seconds).
  On 0.14 it takes about 30 seconds, which is not a hang.
- **Measure on `--release`, always.** A debug build encodes 1080p at about
  6 fps against 30 in release, so any comparison of size, bitrate or frame rate
  made in debug measures the encoder. Debug is still the better build for
  *scheduling* faults, which it exposes and release hides (see the microphone
  note below).
- **"reconnect stopped" with no other reason is usually a panic** inside
  moq-tokio's reconnect task. The panic text goes to stderr, not to tracing, so
  grep the raw log for `panicked`. The first one found was reqwest needing a
  process rustls crypto provider for `http://` relays, now installed in
  `main.rs`. **Do not remove that call**: both `aws-lc-rs` and `ring` are in
  the tree, so rustls will not choose a provider on its own.
- **`RUST_LOG=vdr=debug`** prints per-stream frame rates, texture allocation,
  which physical device was opened, and every keyboard shortcut dispatched.
- **Logs go to a file by default**: `vdr.log` in the data folder
  (`~/Library/Application Support/vdr/` on macOS, `~/.local/share/vdr/` on
  Linux), with the last three runs beside it. The settings window's About tab
  shows the path. The startup line `logging to …` says where an instance's log
  is.
- **Every privacy-sensitive API needs its own key in `app/Dioxus.toml`'s
  `[macos.plist]`, added in the same change as the code.** macOS does not
  prompt or deny a bundled app that lacks one. It kills it (`TCC`, `SIGABRT`)
  on the first call. **This is invisible in development**: running the binary
  from a terminal makes the terminal the responsible process, and it already
  holds the grant, so every local test passes. It surfaces the moment someone
  else opens the `.app`. Crash reports are at
  `~/Library/Logs/DiagnosticReports/vdr-*.ips`; the `termination` field names
  the missing key. Note `dx build` reads `[macos.plist]` and `dx bundle` does
  **not**.

## Load-bearing pins — do not "clean these up"

- **There is no `dioxus` umbrella crate, deliberately.** Depend on
  `dioxus-native` and import from `dioxus_native::prelude`, never
  `dioxus::prelude`, `dioxus::launch`, or the `web`/`webview`/`server`
  features. If a generator rewrites a file here to say otherwise, it is wrong
  for this repo.
- **`dioxus-native` is pinned to the blitz git tag `v0.3.0-beta.4`**, and
  `blitz-dom` is a direct dependency at the **same tag**. Blitz 0.2.x ships
  stylo 0.8, which fails to compile once `derive_more`'s features are unified
  into the graph, and `hang` (via the moq crates) and `iroh` each pull
  `derive_more` in. Check `cargo tree -i derive_more` before concluding the
  pin is no longer needed.
- **Three crates are vendored and patched** under `app/vendor/`, wired in with
  `[patch]` in `app/Cargo.toml`. Each has a `PATCH.md` saying what and why. Do
  not drop one until an upstream release carries its fix:
  - `moq-audio`: fixes echo cancellation (the canceller never received the
    speaker signal, so every call echoed) and exposes its statistics. It also
    taps the samples it encodes (`PublicationOptions::tap`), which is how our
    own tile's talking dot hears us by the same rule as everyone else's.
    On macOS it opens the speaker at the rate the device is running at, so
    Bluetooth earbuds held at their call rate by their own open microphone
    no longer refuse every reopen. And it can hush a publication
    (`Publication::hush`): the device stays open, nothing captured is
    published, measured or tapped, and the canceller's held frame is
    emptied when the hush lifts, which is how a mute leaves a Bluetooth
    headset in call mode instead of flipping it.
  - `blitz-dom`: hit-testing a node that was just removed panicked. So did a
    button mounted and unmounted within one batch of DOM changes (a call
    status flipping twice in a millisecond), when the batch ended. It also keeps
    scrollbar thumbs visible wherever content overflows (blitz fades them out
    until a scroll); the `scrollbars` feature on `dioxus-native` turns them on.
    (A `scrollbar-color` with two colours painting the track is upstream's
    own behaviour, not part of the patch.)
- **The moq stack is moq-video/moq-audio 0.1.21, moq-net 0.3 (0.3.24 or
  later), moq-tokio 0.19.** From moq-net 0.3.24 a read never survives a
  change of route: the library ends the broadcast and bounces the path
  (withdrawn, announced again), and the attendance loop's grace is what keeps
  that from looking like a leave (see "A withdrawal is a leave only after its
  grace" below). Going back below 0.3.24 would make the grace and the
  re-reads harmless but the tests' bounce assertions wrong.
  moq-video's `vaapi` and `nvidia` features are on for Linux only, `openh264`
  (the software fallback) everywhere. The video encoder is not `Send`: it is
  built and flushed on the encode thread. moq-tokio refuses an iroh key file
  others can read, so `settings::identity_path` makes it 0600 first.
  The relay the app is tested against is moq-relay 0.17.19, with which it
  negotiates moq-lite-06; 0.22 and later have no iroh transport.
- **`wgpu` is 30**, fixed by the blitz tag. Our textures are handed to the
  renderer, so the versions must match. Run `cargo tree -i wgpu` before
  touching any renderer dependency. (`Cargo.lock` also has a wgpu 29; it is
  target-gated and never on the host.)
- **Colours on wide-gamut (P3) screens: do not compensate in our shader.**
  wgpu 30's Metal backend applied no colour matching, so sRGB went raw to the
  panel and looked oversaturated. `wgpu-hal` 30.0.2 carries the fix and the
  lock file is on it; whether a P3 screen now looks right has not been judged
  by eye. A correction of our own would double-correct.
- **The updater's release interface** (`update/`). Installed copies look
  for exactly `vdr-macos-universal-<tag>.zip`, `vdr-linux-x86_64-<tag>.tar.gz`,
  `SHA256SUMS` (`sha256sum` format) and `SHA256SUMS.sig` (a raw 64-byte
  ed25519 signature over the exact bytes of `SHA256SUMS`) on the latest
  GitHub release. Renaming any of them, or changing the zip's `vdr/Vdr.app`
  or the tarball's one-folder layout, strands every copy already installed
  on the release it has. A release without the two signature files is
  offered as a link only.
- **The release public key in `update/verify.rs` never changes casually.**
  Every installed copy trusts that key and no other; a release signed with a
  new one is refused by all of them. Moving to a new key takes a release
  signed with the old one that carries the new one.
- **Testing the updater end to end** needs a build with
  `VDR_UPDATE_TEST_PUBKEY=<64 hex>` set at compile time: only such a build
  trusts that key instead, and only it reads `VDR_UPDATE_FEED` at runtime (a
  URL answering with GitHub's latest-release JSON; its asset URLs may be
  `http`). Release builds set neither. The installer refuses a copy under a
  `target/` folder, an `--ephemeral` or `--profile` run and a translocated macOS app, so test
  on a copy of the bundle moved elsewhere.
- **`transcribe-cpp` is pinned exactly (`=0.5.2`)**, the version measured,
  and only `transcribe/engine.rs` touches it: a 0.x interface that moves every
  few weeks. `app/.cargo/config.toml` hands its cmake build two settings
  through `TRANSCRIBE_CMAKE_ARGS`, both load-bearing:
  - `GGML_NATIVE=OFF`, or a Linux build is tuned to the processor that built
    it. With it, Linux x86_64 needs **AVX2, FMA, F16C and BMI2** (Intel
    Haswell, AMD Excavator/Zen, 2013–15 on); ggml turns those on whenever
    native tuning is off and it is not cross-compiling (read in its
    `CMakeLists.txt`). `Engine::load` checks for them and refuses with "this
    processor is too old for transcription" instead of dying on an illegal
    instruction. An Intel Mac has the sys crate's own lower floor (SSE4.2,
    AVX, F16C), checked the same way. Under Rosetta the Intel slice reports
    neither AVX nor F16C and so refuses, though the library ran there in the
    measurements; the Apple Silicon slice is what a Mac runs by default.
  - `CMAKE_OSX_DEPLOYMENT_TARGET=11.0`, or the C++ is built for the build
    machine's SDK version and ggml's Metal code takes a macOS 15 class as a
    hard import (`nm -m` shows `MTLResidencySetDescriptor` as a plain, not
    weak, undefined symbol), which would stop the app starting on anything
    older.
  Changing either, or the crate version, means checking the cmake line in a
  `cargo build -vv` and `nm -m` on `libggml-metal.a` again.
- **The `wayland-share` feature is off by default** so that clippy and tests
  need no PipeWire headers; the Linux package turns it on. CI's "Linux with
  wayland-share" job is the only place its code is linted and tested.
- **`ashpd` is on its `async-io` backend, never `tokio`** (`awake.rs` uses it
  directly): moq-video's `pipewire` feature asks for `async-io`, and ashpd
  refuses to build with both. zbus keeps its `tokio` feature, and from zbus
  5.19 the two mix: a connection made inside our runtime runs on tokio.
- **A Wayland share holds its own portal grant** (`net/share.rs`, `Grant`):
  moq-video keeps the portal's restore token on the `portal::Selection` a
  capture is opened with. A reopen mid-share passes the share's selection,
  so the portal may restore the screen without asking; Share and Change
  screen pass a new one, so the picker comes up. Never one selection for
  the process: a second share would silently get the first one's screen.

## Deliberate, though it looks like a bug

- **The video is positioned absolutely inside its tile** (`participant.rs`).
  As a normal flex child its own pixel size fed back into the layout: hundreds
  of resizes a second, never settling. Likewise the page root is
  `h-screen overflow-hidden`, not `h-full`: a percentage height on the root
  never resolves in blitz.
- **There is one tokio runtime**, a `OnceLock` static in `net/runtime.rs`,
  never dropped. Dropping a `Runtime` blocks until its tasks park, which on the
  UI thread is a freeze.
- **`FrameTap` is one frame deep and overwrites.** A correctness requirement,
  not an optimisation: the bounded queue it replaced made calls publish at
  2 fps, and the symptom looked entirely like a network fault.
- **`vdr --who` must stay invisible to the room.** It reads who is there
  over a session with a subscriber and no publisher: nothing of ours is
  announced, so no member's attendance loop has anything to show. Its socket
  tests (`net/roster.rs`) fail if a member is given a tile or the relay is
  offered any path that is not a member's; keep them that way when changing
  it. It refuses a room behind a door, because a host counts every session
  it accepts as a guest (Network tab, its own tile's border). It never opens
  the app's log, settings or identity, and reads `rooms.json` with
  `RecentRooms::peek`, which does not even tighten its mode.
- **Two processes can share one camera on macOS.** `--camera` tells two
  windows apart; it is not a workaround for `DeviceInUse`.
- **The microphone capture driver runs on its own thread, and must.** It is
  `!Send`, so it cannot be `tokio::spawn`ed, which makes awaiting it beside the
  video encode loop in one `select!` the obvious move. That compiles and
  silently does not work: **the encode loop never yields while frames are
  arriving** (its only `.await` is the sleep it reaches when there is no
  frame), and two futures in one `select!` are one task. The symptom is not
  scheduling-shaped: audio sets up perfectly and then nothing arrives. **And it
  looks fixed in a release build**, where the work fits between frames.
- **Every way in offers our broadcasts as one stream** (`sessions::Gate`):
  each gate claims each path under the identity its outbound route was
  given, so a relay stopping, the call moving or the spare taking over is
  carried across by the library in place, with no new broadcast and no
  withdrawal (`routes.rs` pins it). Two identities at one path are two
  streams: a switch between them restarts readers, and a read left on the
  old one keeps its session uploading. A broadcast made again (a share
  restarted, an app restarted) is a new identity, as it must be: its groups
  count from zero.
- **Readers follow the path themselves** (`follow::Streams`, the library's
  `follow`): another identity taking a path keeps it listed, so the
  attendance loop never sees it; each reader starts again on each new
  stream, player replaced. A read that ends on a stream still served asks
  again on a doubling wait (`follow::Again`), never four times a second.
- **Every session a join dials gets a peer handle of the inbound origin**
  (`Link::Peer`, in `sessions.rs` and `call.rs`'s `connect`), not the
  default local one. On a local handle a route names no session
  (`RouteInfo::peer_node` is `None`), and that is how arrival, host borders,
  `--stats`' `node` and our own views in node health know the way in. The
  only other difference that reaches a join is that the session asks its
  peer for the whole room rather than for what our readers want, which the
  attendance loop asks for anyway. Sessions we accept as a host keep the
  local handle, so a route naming no session is a guest's; `--who` keeps it
  too.
- **A withdrawal is a leave only after its grace** (`net/grace.rs`, 2.5 s).
  A path is listed absent only when nothing that reaches us serves it (the
  only way to them went, or they rejoined at once); listed again within the
  grace it is no leave, and their readers are already reading it again:
  no `Left`, no presence forgotten, no hang-up in a call that is not a room.
  A goodbye said in presence makes every withdrawal of theirs a leave at
  once, and a share whose presence says it stopped comes down at the next
  once-a-second look; only an abrupt leave pays the grace, on top of the
  session's linger.
- **A host's sessions to the relay carry the room only because it reads
  the room.** A client session on a local-link origin asks its peer only for
  what that origin's readers want (moq-net's `discovery.rs`); the host's
  attendance loop reads everything, so it asks for everything. A bridge
  nobody reads carries nothing (`routes.rs` pins it).
- **A video tile with no frame for five seconds, while that person's
  presence says the camera is on, asks for their broadcast again**
  (`follow::STALLED`), and counts it (the log, `video_stalls` in `--stats`).
  A safety net: a read left on a copy that went quiet without ending was
  seen on stock moq-relay 0.14, and nothing on moq-lite-07 is known to need
  it. Retire it once runs show it never fires.
- **A person's volume above 100% is applied to the samples in our code**
  (`audio/boost.rs`, behind a limiter), not through the sink: moq-audio's
  sink volume stops at 1. The part up to 1 still goes through the sink.
  The slider's value is squared into a gain (`boost::heard`), so 200% is
  four times the signal: a plain multiplier sounded uneven.
  The talking dot is taken from the samples before either, so it never
  changes with the listener's setting.
- **Audio is not video's shape.** Video is newest-wins end to end; audio is
  buffered and loss-tolerant, and the two are never aligned to each other.
  `net/audio.rs` sets the decoder's `max_age` explicitly because the default
  (zero) is the video posture; that value is load-bearing. Catch-up
  (`audio/catchup.rs`) bounds a peer's lag, and its thresholds are measured
  against the sink's buffer just before each write.
- **A display name is a claim, not an identity.** Everything is keyed on the
  endpoint id; names are cleaned (`name::clean`) on the way out *and* on the
  way in, because a sender is never trusted to have done it.
- **Presence fields all have serde defaults**, so a peer on an older build
  ignores what it does not know and a newer one fills in what is missing. Keep
  that when adding a field, with a test both ways.
- **The connection report (`link`, `seen` in presence) is behind the
  Network tab's switch for it, on unless someone turned it off, and off means
  neither publish nor show**: the fields
  are absent, so the document is byte-for-byte an older build's, and no bars or
  People section appear. Both fields are read leniently (`quality::lenient_*`),
  because one parse error in a presence document ends listening to that peer.
- **`via` and `held` in presence are said always, behind no switch**: where
  our media goes (`"relay"`, `"guests"`, a backup relay's tag
  `relay:<8 hex>`, or a host's endpoint id) and the sessions we hold (hosts
  by id only, never a door, backups by tag only, never a link, plus
  `"relay"` while the session to where the room meets is up; at most
  `web::HELD_MAX`). A peer that says neither is drawn with an assumed line to
  the meeting place. **A backup is drawn by its tag**, as a node of its own
  (`web::Kind::Backup`), for every tag anyone names in either field, us
  included, at most `web::BACKUPS_DRAWN` (ours first, then the most named,
  then by tag, so one sender naming many cannot crowd out the rest); a tag
  past that is read as a build without backups reads every tag (its
  `lenient_via` makes it nothing said and its `lenient_held` drops it; both
  pinned in `web.rs`). A saved backup nobody holds or names is not drawn.
  A receiver's report names a backup by its tag too (below), so which
  relay carried someone is observed, never inferred. They are what the Topology tab's map of the room is built
  from (`net/web.rs`), so they go out at once when they change, in the
  announcer's existing poll, not at the clock refresh. Read leniently and
  cleaned with the sender's id, like `seen`. **"relay" means wherever the room
  meets**, which in a room hosted with `--host` is its creator: a guest there
  cannot tell its far side from a relay server, so the map works it out from
  `meets_at` and who is in the room. Each receiver's report (below) names
  only the last hop towards it; everything before is stitched from other
  people's reports and senders' words.
- **A host heard of during the call is dialled then**, not at the next
  join (`net/sessions.rs`, `Learned`): presence's door goes to the join as well
  as to `rooms.json`. Two hosts that have not dialled each other make two
  rooms when the relay stops, so a host dials every host below its id,
  whichever joined first. Every join therefore holds a set of sessions, the
  relay alone until a host is heard; on the wire that differs from the old
  single session only by our gate's hop in our routes and `"relay"` in
  `held`. The session is hung up when presence says the host stopped or
  names a new door. **A leave is not enough to hang up**: a host's leave is
  read off its presence going, which is also what our only link to it
  failing looks like, so a host that left is let go only once its session has
  ended. Never on a bounce: the leave comes from past the attendance grace.
- **A room's backup relays are dialled beside its main relay, as relays**
  (`net/backup.rs`, `net/sessions.rs`): from the invite link, the room's
  entry in `rooms.json` and the room's presence (below). The order everyone shares is
  the main relay, the backups by tag, then the hosts by id (`backup::Way`),
  so when the main relay is down everyone meets on the first backup they all
  reach, and the spare sits on the first backup we chose (from our link or
  kept as our own) while the main relay carries, never on one we only heard
  announced (`backup::Handed`, `sessions::may_hold_spare`): that one gets
  our media only when the call fails over to it. Where a backup came from is
  its `told_by`, kept in `rooms.json`; chosen and announced is chosen, and
  pasting an announced one on the tab makes it chosen. A backup has no door and no host's price, and the quiet detector
  judges it as it judges the main relay (its own doubling hold), so a backup
  that freezes while carrying is left too. Its link, with its own token, is
  dialled only to it: never sent to another relay, logged (the log says
  `backup <8 hex>`) or shown. A member with an older link (no backups) is on
  the main relay only until someone's presence names a backup (below); with
  the main relay down before that it is absent: a partition with no host,
  accepted. A move of the call (`moved`, `--bounce`) is only to
  a host or the main relay; while the call is on a backup, a move to a host
  we hold goes there, and otherwise the backup keeps it.
  **Added or removed on the Topology tab, applied to the running join**:
  the interface alone decides the set a join uses (`net::refresh_backups`:
  the invite's, then the kept ones, through `backup::usable` for the switch
  on announced ones) and hands it over `door::Doors`' watch; the join dials
  the new ones and retires the rest make-before-break
  (`sessions::reconcile_backups`). Presence adds backups through
  `refresh_backups` too, never to the join directly. A
  removed relay is kept in `dropped_backups` by identity, and the backup
  carrying the call while the main relay is unreachable cannot be removed.
  The tab's field holds a token: it is emptied on success, when the window
  closes and when the room changes, and no refusal quotes it. A backup's
  session coming up refreshes its month (`HostNews::BackupUp`), at most
  hourly, never adding one or lifting a removal.
- **`backups` in presence is a secret field, and a trust decision**
  (`backup::Announced`): the full links, tokens and all, of the backups our
  join holds that work for us (live for `sessions::HOLD`, so never one that
  refused us; `sessions::said_backups`), sorted by tag, at most four, absent
  when empty so the document is byte-for-byte an older build's. Read so that
  it **cannot fail** (`backup::lenient_announced`, through a `Value`): a
  parse error's text would quote the token into the log. Cleaned again with
  the sender's id (`backup::from_presence`: not the main relay, not an
  `iroh://` link to the sender or to us), and passed to the interface once
  per link per join (`HostNews::Backup`, `RoomNews::passed`), which decides
  everything: the switch (`--[no-]announced-backups`, the Topology tab's
  "Use backup relays the room announces", on by default), removals
  (`dropped_backups`) holding against it, and **an announced backup only
  fills a free place** (`backup::takes`), never displacing one in use. Two
  tokens for one relay: an announced one replaces the kept one only when its
  JWT `exp` (read unverified, `backup::expires`) is later; a tie or an
  unreadable token keeps what is kept. Under `rooms.json`'s cap a backup from
  a link outranks announced ones (`backup::settle`). With the switch off
  nothing announced is kept, dialled or passed on (the join's set is what
  we announce), and our copied invite leaves announced ones out
  (`Room::invite`); what was announced meanwhile is held in memory for the
  join, so turning it back on takes it in at once. **Anyone in the room can
  announce any relay**: everyone using announced backups dials it, and that
  relay sees their addresses and presence, and carries their media once
  they fail over to it, never a standing spare. Accepted, and said beside the switch and in `docs/settings.md`.
  Never `Debug`, log (`backup <8 hex>` and counts only), `routes.json` or
  screen. A presence document is read only up to `call::PRESENCE_BYTES`
  (64 KiB). `--who` passes no news to its reader, so it keeps, dials and
  prints none.
- **Which way media travels on each link comes from `routes.json`**, a
  track of its own in the control broadcast beside presence, **asked for only
  while someone has the map open** (the Topology tab, with the settings
  window open). Each receiver says, for every other person, the one thing
  it observes: which of its own sessions their media came in on (the
  meeting place, a backup by tag, a host by id, or `"guest"`, a session
  someone dialled to it; `arrival::last_hop`). A viewer stitches those
  into paths (`web::build_reported`): the last leg as observed, the leg
  before from that host's own report when the media came through a
  person, and before a relay the sender's `via`, kept only where someone's
  `held` says a session joins it to where the media was seen. Where
  nothing joins them the path goes straight there and is shown as where
  the sender's word and its receivers part. More than two hops (a host on
  a host on the relay) cannot be seen from the relay's side. The module doc
  of `net/web.rs` says what is observed, said and inferred.
  Costs nothing unseen, and keep it so: the map's mount sets
  `PeerStats::set_map_open`, and only then does `attend` keep a
  `follow_routes` reader per peer; the writer (`publish_routes`) waits on the
  track's demand (`wanted_changed`) and writes nothing, and `note_routes` works nothing out,
  while nobody is subscribed. The log says `following N people's routes` /
  `following nobody's routes` and `our routes are (no longer) asked for`.
  Someone who reports nothing is drawn from `via`/`held` as before reports.
  Each reader follows the person's control broadcast across streams
  (`follow::Streams`), so another stream of it (an app restarted) is read
  at once. The document is capped at 16 KB before parsing and read field
  by field (`web::clean_reported`); one of another version is nothing said.

## Layout, paint and input gotchas

- **A video tile that measures 0×0 never paints**; the widget returns early,
  silently. Check the log for `camera target resized to WxH` (the tile) and
  `source now WxH` (the video), not just the window.
- **The host colour is one theme token**, `--color-host` in `tailwind.css`
  (classes `border-host`, `border-host/40`), and `components/colour.rs`
  holds the same hex for inline SVG and styles, which no class reaches. A
  test fails if the two differ: change both.
- **Inline SVG icons need two things** (`components/icons.rs`): an `xmlns`
  attribute on the `<svg>` (blitz hands the subtree to usvg, which rejects a
  root outside the SVG namespace, and logs it only under `blitz_dom`), and a
  **plain colour** on the parent (`text-white`, `text-[rgb(…)]`), because
  `currentColor` becomes the computed colour and Tailwind v4's palette is
  `oklch()`.
- **The Topology tab's map is a widget, not an inline SVG**
  (`components/settings/room_map.rs`): blitz re-parses an SVG subtree on any
  change and its children take no clicks. Blitz calls every widget's `paint`
  on every window paint, so the map caches its `Scene` and rebuilds it only
  when the drawing or the size changes. Its square is two boxes: on one flex
  item with `w-full max-w-[…] aspect-square`, taffy derives the height from
  the unclamped width (read in taffy's source, not seen). It is up to 560 px
  and bounded by the window's height too (`max(160px, min(560px, 80vh -
  136px))`), so the square fits under the tab's heading without scrolling.
  The tab's switches (hosting, host borders, moving the call) are under the
  map for that reason, reached by scrolling: anything
  put above the square makes that bound wrong.
- **The map shows direction by motion**: a carrying line is one light line
  and white dashes drift along it from sender to receiver, two lanes for a
  link carrying both ways (`web_layout::dashes`, `lanes`). Half-white,
  half-grey lines were tried and read as broken lines. The lines and nodes
  stay cached; only the dash layer is built per frame, between them, from
  wall-clock time (`web_layout::DASH_SPEED`), never a frame count. **It is
  the one deliberate exception that redraws continuously**: its widget's
  `requires_redraw` is `true` while the Animate switch is on
  (`Settings::animate_map`), a line moves and blitz painted it within the
  last 250 ms, which is only while its tab is on screen, since the map is
  mounted only then. Blitz-shell then redraws once per display refresh
  (`AutoVsync`), repainting the whole window each time. Over
  `web_layout::MOVING_MAX` carrying lines only the focus's paths move.
- **A backup relay on the map is a relay's square framed twice**, on the
  arc at six o'clock right after the main relay (id order: a tag sorts just
  after `relay`), named `backup <8 hex>` (`backup::spoken`) and never by a
  link. **Never a colour**: the host colour means "can host" and the four
  health colours are the badges'; and never dashed, which is a relay nobody
  reaches. While the room is on a backup the main relay is that lonely
  square, and its readout says which backup took over. `--fake-web
  <people>,<relays>,<backups>` draws them, falling over to the first backup
  every fourth phase; a test pins the map of every made-up room without
  backups to a digest, so drawing them changed nothing there.
- **The map shows how healthy the meeting place, each backup relay and each
  host look from here** (`net/health.rs`'s verdicts): a badge at the node's top right on a
  disc of the square's background, its colour the tiles' signal bars'
  (`colour::GOOD`, `HELD`, `POOR`, `UNKNOWN`, the bars' classes converted
  to sRGB, since the widget cannot take `oklch()`) and its shape a second
  cue (disc, half disc, triangle, hollow ring). Selecting the node says the
  verdict, why and the figures behind it. Nobody else gets a badge: never
  us, never someone who does not host, never a relay that is neither the
  meeting place nor a backup. **It costs nothing while the map is
  closed**: the call writes `PeerStats::set_health` on its stats tick only
  while `map_open` is set, and empties it once as the map closes. The
  figures are rounded in `health::shown` (round trip to 10 ms, loss to a
  whole percent) so the poller's compare sees no jitter, and the drawing
  holds the verdict alone, so a figure that moves re-renders the words but
  never rebuilds the scene.
- **A post is the program's words, never ours, and never the room's.**
  It travels as `Event::Post` through the transcriber's listeners
  (`Transcriber::post`), so the panel, the transcript file and the socket's
  followers see lines and posts in one order with no plumbing of their own;
  it reaches no tap, no model, no presence field and nothing on the wire.
  Keep it so: nothing a program sends has a path to the audio or the call.
  In the file every line of a post starts `>> ` (`file::format_post`),
  where a phrase starts with its time and the header with `# `.
- **The tool socket never waits on a program.** Each follower has a
  bounded queue (`tools::server::QUEUE`) offered with `try_send`; a full one
  drops the follower. Writes happen in the connection's own task, with a
  timeout, and the hub's mutex is never held across an await. The socket is
  0600 and every connection's peer uid is checked (macOS's handling of a
  socket file's mode on connect was not checked, so the uid check is the
  guard that counts). One vdr per data folder serves it, by an `flock` on
  `tools.lock` (`File::try_lock`, read in std's source to be `flock` on
  Linux and Apple), so a socket file found while holding the lock is a dead
  run's and is replaced, and another live vdr's is left alone. A vdr that
  found it in use tries again at the next status change or switch touch,
  not on a timer.
- **Video tiles are flex rows, not a grid** (`components/layout.rs`), with
  zero-height line breaks per breakpoint. The box *is* the card; the paint code
  crops the sides when a box is narrower than the video.
- **Compact view is the one arrangement computed from a measured size**
  (`layout::compact`, `C` by default; local only, reset when the call ends).
  Only our room, edge to edge, our own share never and our own camera behind
  a Profile tab switch. Blitz has no element resize event and no container
  queries, so `components/measure.rs` lays an empty widget over the tile area
  and passes on the size each paint gives it, only when it changes; its
  `requires_redraw` is `false`. It cannot feed back: it and the compact cards
  are absolute, so nothing they do sizes the area. Cards are placed in whole
  CSS pixels from cumulatively rounded edges, so neighbours share an edge
  exactly. Every card stays mounted: the view re-dresses the same keyed list
  (`hidden` for whoever it leaves out, whose tile goes on sampling them). A
  camera *covers* its box there (`Fit::compact`, cropping either axis) and
  corners are square; outside compact view not a pixel of the paint path
  changes. The bar lies over the bottom and shows on `group-hover` (blitz
  clears hover when the pointer leaves the window), forced visible while one
  of its menus is open; the corner button is the way out that needs no hover.
  Starting our share switches to it and stopping switches back, unless the
  person toggled in between (`layout::CompactView`).
- **Overlays take clicks** on this blitz tag, so menus and the settings window
  are real overlays. Things with a positive z-index stay mounted and are hidden
  rather than removed.
- **A key press only reaches us while something of ours has focus.** Blitz
  sends a key to the focused element, and with none to `<html>`, above every
  handler we can attach. The call screen's root element holds focus for the
  shortcuts and takes it back on blur (`components/keys.rs`). A text field
  must set `KeyFocus::set_typing` on mousedown *and* focus, and clear it on
  blur, or shortcuts fire while someone types.
- **Menus get their keys from the page's handler, not focus.** A click on a
  tile's label leaves the root holding the keyboard, so the keys that act on
  an open tile menu (`J`, `I`) are dispatched in `call_screen.rs` by reading
  `OpenMenu` for whose menu is open (`tile_menu::menu_owner`), and run the
  same `tile_menu::act` as a click.
- **Cmd+0 (Ctrl+0) also resets the page zoom**, as do Cmd+= and Cmd+- zoom:
  blitz-shell acts on them before passing the key on to us, with no way to
  stop it (read in its `window.rs`). Cmd+0 is the main room's default anyway;
  zoom is reset only if someone had zoomed.
- **Digits with Cmd or Ctrl are read by position** (`hotkeys::read_key`), so
  the subroom digits work on layouts whose top row is not digits (AZERTY).
  Not with Shift, which still goes by its character (`!`), so the subroom
  digits refuse Shift as their modifier.
- **Move focus only from an event handler or `onmounted`.** From a spawned
  task or an effect, `set_focus` can run while Dioxus holds the document and
  panics ("RefCell already borrowed").
- **Do not hold a signal borrow across a write to the same signal.**
  `if let Some(x) = *sig.peek() { … sig.set(…) … }` keeps the read guard alive
  for the whole block and panics at the write. Read into a local first.
- **Signals are `!Send`.** What a worker thread discovers reaches the interface
  as messages over the existing channel (`channel.rs`), never as shared
  signals.
- **Any wake of the page repaints the whole window**, whether or not anything
  changed: blitz asks for a redraw whenever the virtual DOM had work, with or
  without mutations. So a polling thread sends a message only when its value
  differs from the last one it sent (`components/microphone.rs` is the
  pattern), and a value that never repeats exactly (an audio level) is reduced
  to what is drawn (a bar width) before comparing. Measured on macOS: the app
  idled at over half a core before this and at about 1% after.
- **The video widget does not ask for continuous redraws.**
  `VideoPaintSource::requires_redraw` is `false`; a `FrameSlot` watcher wakes
  the tile when a frame is published or cleared (`components/participant.rs`).
  Returning `true` there repaints at the display's refresh rate with no video
  on screen. Anything that moves at a rate of its own is driven the same
  way, from a thread that wakes one component at that rate and parks when
  nothing moves; the room map is the one exception, above. A wake of one
  component still repaints the whole
  window: blitz-shell's `redraw` resolves the document, calls every widget's
  `paint` and renders the one scene (read in the source).
- **`overflow-y-auto` makes the other axis scroll too**, and scrollbar thumbs
  are always visible here, so a pane a pixel too narrow for its content grows
  a bar along the bottom. Add `overflow-x-hidden` to a pane that should only
  scroll vertically.
- **No tooltips**: blitz ignores `title`.
- **A post's text keeps its line breaks with `whitespace-pre-line`**
  (`components/transcript.rs`): blitz hands `white-space-collapse` to
  parley, which keeps CR and LF as forced breaks under preserve-breaks
  (read in blitz-dom's `stylo_to_parley.rs` and parley 0.12's
  `resolve/tree.rs`, not yet seen on screen).

## Conventions

- **Tailwind v4 via dx's built-in compiler** (no npm). `tailwind.css` is the
  input; `assets/tailwind.css` is generated and gitignored. Never edit or
  commit it.
- **Every class is a whole string literal.** Tailwind finds classes by scanning
  source text, so one assembled with `format!` silently never generates a rule.
- **If a class appears to do nothing, check the generated file before blaming
  the renderer**: `grep '\.the-class' app/assets/tailwind.css`. A utility that
  generated no rule looks exactly like one this renderer does not support.
  Three things worth knowing about `dx` 0.7.10:
  - It runs the Tailwind binary on every build, but discards its output and
    result, so a failed run leaves the previous file in place **silently**.
    `just tailwind` shows what it would have said.
  - An unchanged rebuild does not rewrite the file: an old mtime means "output
    identical", not "step skipped".
  - `dx serve` leaves a `tailwindcss --watch` process writing that same file,
    and the watcher lags *deletions*.
- **Settings code never panics.** A missing file is the first launch, a
  corrupt one is a log line and defaults, and one bad field costs only itself.
  Changes go through `Settings::update`, a read-modify-write off the UI
  thread.
- **Buttons use `components/button.rs`**; its `shrink-0 whitespace-nowrap` are
  load-bearing, not decorative.
- **Nothing secret in logs or on screen.** A room URL can carry a token
  (`?jwt=…`) or a hosted room's door (`?door=…`); `net/call.rs` has the
  helper that redacts both for a log line. A new secret parameter goes in its
  list. `--host` prints its invite with `println!`, never through `tracing`,
  because the log is a file people attach to bug reports.
- **Nothing anyone says goes to the log, at any level**: a transcript line,
  a segment's samples, a model's output. Counts, lengths and timings only.
  `transcribe::worker::Line` and `feed::Piece` have hand-written `Debug`
  impls that leave the content out; keep it so for anything that carries
  speech. A program's post is treated the same, its tool's name included:
  `worker::Post`, `tools::wire::Request` and `tools::cli::Command` have such
  impls, each with a test.

## Layout of `app/src/`

| Path | Role |
|---|---|
| `main.rs`, `args.rs` | entry point, CLI (`--relay`, `--listen`, `--dial`, `--host`, `--loopback`, `--camera`, `--camera-off`, `--test-pattern`, `--no-audio`, `--host-rooms`, `--move-calls`, `--move-call`, `--bounce`, `--show-routes`, `--announced-backups`, `--no-announced-backups`, `--ephemeral`, `--profile`, `--quality`, `--encoder`, …; `--transcribe`, `--tools` and `--keep-mic-open` for testing; `--who` is read apart, in `who.rs`, `--follow` and `--post` in `tools/cli.rs`, `--transcribe-file` in `transcribe/cli.rs`, and the hidden `--model-list`/`--model-fetch` in `transcribe/`) |
| `settings.rs` | what the app remembers between launches, the data folder, the log path |
| `hotkeys.rs` | keyboard shortcuts as a pure table: actions, chords, the keymap (an action is bound to a chord, or, for the subroom digits, to a modifier held with 1 to 9: one row, stored as `"join_subroom": "cmd+digit"`), which key a press is, ids a newer build left kept for saving. No UI in it |
| `name.rs` | display names: cleaning, the short id, which label to show |
| `subrooms.rs` | subrooms as names: which are open, the one order the panel, the tile groups and the shortcuts all use (it depends on the set of names alone, so everyone sees the same), the name a new one takes (pure) |
| `rates.rs` | the last minute of what each outgoing stream sent, and the Network tab's chart scale |
| `net/quality.rs` | the connection report's wire shape, rounding and cleaning, what good/held/poor mean, the grid's `blame`, a peer's report history |
| `net/report.rs` | gathers our report from `Metrics` and each peer's entry, once a second from the attendance loop |
| `net/health.rs` | each node's health (the relay, each backup relay, each host), measured only: our sessions' round trip, loss on the way up and traffic over a few seconds, receivers' views credited to the node a sender goes through, a verdict (good, held, sluggish, unknown) that one person's network cannot make, its log and `--stats` forms, and `Shown`, the verdict rounded for the Topology tab's map, which gets it only while open; nothing in presence or in routing (pure) |
| `transcribe/engine.rs` | the speech runtime, the only code touching `transcribe-cpp`: load a model file, 16 kHz mono samples to text, at most four threads, Metal on a Mac, the processor check. `Send`, not `Sync`: one per worker thread |
| `transcribe/worker.rs` | the transcriber: `Transcriber` (on with a model, off, status, listeners of lines, posts and status, counts; `post` hands a program's post to the listeners and nothing else), one worker thread with one loaded model, freed when off; each turn-on a generation, so nothing from an old one gets out; a short lone word kept as a line unless the model doubted it (counted, `doubt.rs`); `--transcribe` |
| `transcribe/doubt.rs` | which short lines are the model's invention: a word or two from under two seconds of audio whose least sure token is under a floor; only for a model that gives a confidence, which Parakeet does and Moonshine does not (0.62 unless the dial in that model's row of the Experimental tab says otherwise; `Model::confident` says which models have one, saved in hundredths as `transcribe_floor`; 0 drops nothing); the measurements behind it; the dial's steps (pure) |
| `transcribe/feed.rs` | the taps: `Feed` (on, off or paused as one atomic, a generation of its own per turn-on and per pause or resume, the bounded channel to the worker, segments lost on the way in, our id) and `Tap`, one per person (a peer's decoded voice in `net/audio.rs`, our microphone after echo cancellation in `audio/control.rs`), which holds a cutter only while on and the person is in our room (`in_our_room`, pure), never waits, and is a drop guard |
| `transcribe/queue.rs` | the segments waiting for the model, oldest said first, bounded by the audio waiting; dropping the oldest and being behind (pure) |
| `transcribe/switch.rs` | the Experimental tab's switch: `Transcription` (the switch and the chosen model as saved, the downloads, one task that starts and stops the transcriber), what to run (`want`, pure), the call screen's pause (`pausable`, `under_pause`, `stays_paused`, pure; held by the transcriber, never saved) and what the tab draws, sent only when it changes |
| `transcribe/file.rs` | the transcript file: one per join in `transcripts/` in the data folder (0700, files 0600), made on the first line or post, appended and flushed per line; local time (`Stamp`), the file name and the line and post formats the panel's copy shares (pure); whether a join is going on (`in_join`), what "in a call" means for a post |
| `transcribe/cli.rs` | `vdr --transcribe-file`: a WAV's text, printed, then exit, with no window, devices or log file; its command line and WAV reader (pure) |
| `who.rs` | `vdr --who <room>`: who is in a room, printed, then exit, with no window, devices, settings or log file. Its own strict command line (read in `main` before logging starts), a recent room by name, when the room has settled, the text and `--json` output, exit codes (pure) |
| `tools/wire.rs` | the tool socket's JSON lines: the version, requests and their errors, every message's shape, times as RFC 3339 UTC, a post's cleaning and caps (pure) |
| `tools/backlog.rs` | the last minutes of lines and posts a new follower is sent first, by time, bounded by age and count, never from before the join (pure) |
| `tools/server.rs` | the tool socket: `Tools` (the switch, served while transcription runs, the lock file and a stale socket, the peer check), the hub every line and post is offered to, each connection's hello, request and answer, the tab's `View` |
| `tools/cli.rs` | `vdr --follow` and `vdr --post`: their strict command line and durations (pure), the blocking client, exit codes |
| `transcript.rs` | the transcript panel's entries, lines and programs' posts (by when said or arrived, capped), the marked range, the copy text, whether the pane is at its bottom, each speaker's name colour (one of eight, in the order peers first speak, per join; ours stays blue) (pure); the panel (with Pause / Resume in its header) and its bar button are `components/transcript.rs` |
| `recent.rs` | recent rooms: the list, pin/remove/cap, a room's identity, relative times, its hosts and backup relays (`backups`, `dropped_backups`; added, removed and refreshed by hand: `add_backup`, `drop_backup`, `backup_reached`; `dropped_backup` for presence) and the invite that carries them (announced ones only while the switch is on), `rooms.json` (owner-only, holds room tokens and every backup's: never display or log a stored link) |
| `awake.rs` | keeps the machine awake during a call |
| `update/` | checking for, verifying and installing a newer release: `release.rs` and `verify.rs` are pure, `fetch.rs` the network, `install.rs` the swap and restart |
| `transcribe/models.rs` | the speech models on offer: the pinned table (URL by revision, size, SHA-256, licence, attribution line), `BASE` (the one place naming the host), file names, resume-or-restart and the server's range answer, progress throttling, the hidden `--model-list`/`--model-fetch` command line (pure) |
| `transcribe/fetch.rs` | fetching a model into `models/` in the data folder: into a locked `.part`, resumed after a break, renamed only once size and SHA-256 match; deleting; `Models`, the handle the interface drives over a channel; running the hidden commands (stdout, no window, no app log). Ready is the final name (which carries the hash) at the table's length, so nothing is hashed at launch |
| `channel.rs` | shared single-slot channel primitive |
| `audio/` | `Controls` (what is asked of the microphone: mute, whether muting keeps it open, the chosen input; what the call's owner has; level, each person's volume), device enumeration, `boost.rs` (a person's volume: its split between the sink and a boost above 100%, and the boost's limiter), `catchup.rs`, `voice.rs` (whether a peer's audio holds a voice, for their talking dot: rate conversion to 16 kHz mono and re-framing for the `earshot` detector), `segment.rs` (each person's audio cut into speech segments for transcription, 16 kHz mono with when each began: the same detector without the dot's loudness floor, pre-roll, pause, minimum and maximum length, holes in the audio; its module doc says where the two taps are) |
| `camera/hooks/` | chosen device, on/off, persistence, the stream and its watchdog |
| `camera/pattern.rs` | the test pattern (`--test-pattern`): generated frames, and the thread that feeds them in where a camera's go |
| `camera/frames.rs` | `FrameSlot`: newest-wins handoff, with its own neutral `Frame`/`Pixels` |
| `camera/paint/` | `VideoPaintSource` (a blitz `Widget`), wgpu upload, fit math |
| `net/call.rs` | a call over iroh + MoQ: rooms on a relay, direct calls, hosting a room (`--host`), presence |
| `net/follow.rs` | reading what a peer offers (video, voice, screen) for as long as they are here: follows the catalog, asks again for a broadcast whose read ended (at once once it has closed, backing off while it stays open), and replaces a video player that delivers nothing for `STALLED` while their camera is said to be on |
| `net/grace.rs` | withdrawals waiting out their grace, per person and strand (presence, camera, screen): which are a change of route and which a leave (pure) |
| `net/sessions.rs` | every join: the main relay, its backup relays and the room's hosts dialled together, those saved and those heard of during the call (`Hosts`, at most eight: those whose session works, then the lowest ids), and the backups as the interface's set changes (`Backups`, `reconcile_backups`), each backup's state for the Topology tab (`PeerStats::backup_reach`), the backups we announce (`said_backups`): which session carries our media, and moving it; a change of route reaches viewers as a bounce of the path, read again from the newest group |
| `net/arrival.rs` | through whom each person's video arrives: the session of ours its route came in on (observed, `RouteInfo::peer_node`, kept as a way in by `Ways`) and the host they say they send to first (their word), and where ours goes, for the log, `--stats`' `node`, node health and the host borders on tiles (`read`, `last_hop` and `through` are pure) |
| `net/moves.rs` | moving the call to a host, an experiment: the presence field, which choice wins, the bounce order (pure) |
| `net/price.rs` | what each way into a room costs: a link's price (set at the dial) and our offer's (carrier or spare), by kind of way and its step; the table, why no two ways tie and the spare never carries while its carrier lives, and where health-scaled prices will go (pure) |
| `net/web.rs` | the room as a web of nodes for the Topology tab: the `via`/`held` presence fields and the `routes.json` document (each receiver's way in per sender: wire form, lenient reading, cleaning, id prefixes), stitching those into paths with senders' words, and the pure graph built from every entry (backup relays by tag, at most four), with each link's streams counted per direction, where a sender's word and its receivers part, and which node each health verdict belongs to (`with_health`) |
| `web_layout.rs` | where the Topology tab's map puts each node (one ring with the relays, backups among them, at six o'clock, a thin inner ring for people past about ninety; in a unit square, from counts and order only) and its name (radially outside it), which lines it draws, how a line bows round a node it does not end at, where its drifting dashes are and which lines have them, what a selection keeps lit, and the made-up room of `--fake-web` (reports, every health verdict and, if asked, backup relays and a fall-over to the first included) |
| `net/roster.rs` | `--who`'s network half, a child of `call.rs` so it reuses `controller_of`, `participant_of` and the presence reader `listen`: one subscribe-only session, no redial, no key of ours over `http(s)` and a throwaway one over iroh |
| `net/door.rs` | a hosted room's door: its name, the secret guests present as `?door=`, the check (pure); `Doors`, what the interface hands the call for a join (our door, the room's hosts, its backups as a watch) |
| `net/backup.rs` | a room's backup relays, kept and passed on in the invite as `host=` values that are links: cleaning a link (http, https or iroh, its token alone), the `relay:` tag that names one without its link (and how a log line says it), the order of ways in (`Way`), which link wins (newest from a link, the later JWT `exp` when announced: `expires`), expiry, removed ones staying removed, caps (links before announced ones), the `backups` field of presence (`Announced`, read so it cannot fail, cleaned with the sender's id, `takes`), what the Topology tab refuses and why (`refused`), how a backup is shown (`shown`), the switch on announced ones (`usable`) and the set a join uses (`in_use`) (pure) |
| `net/audio.rs` | the audio half: each peer's voice in, the call's echo canceller |
| `net/microphone.rs` | our microphone in a call: the owner of its capture on the microphone's thread (open while unmuted, or kept open; a new track at each unmute and each input; the taps), and `Open`, the seam its tests feed from memory |
| `net/share.rs` | screen sharing: capture and its own broadcast |
| `net/loopback.rs` | the in-process H.264 round trip |
| `net/runtime.rs` | the single tokio runtime |
| `components/` | `call_screen.rs` (the page and its key handler, the room keys and the open tile menu's included, compact view's switch), `layout.rs` (rows, share mode and compact view), `measure.rs` (the tile area's size, for compact view), `tile.rs`, `tile_menu.rs` (a person's menu, its items' key hints), `participant.rs`, `bar.rs`, `microphone.rs`, `share.rs`, `subroom.rs` (the subroom panel, with each row's key hint), `device_menu.rs`, `connect.rs`, `recent.rs` (the recent rooms list), `keys.rs`, `icons.rs`, `button.rs`, `stats.rs`, `signal.rs` (signal bars) |
| `components/settings/` | the settings window: a `Tab` variant plus a component per tab (`profile.rs`, `keyboard.rs`, `updates.rs`, `network.rs`, `topology.rs`, `experimental.rs` (transcription, and the tool socket's switch, disabled while transcription is off), `about.rs`); `backups.rs` is the Topology tab's backup relays section (list, add field, Remove, Copy invite); `room_map.rs` is the Topology tab's map, a blitz `Widget` painting lines and shapes with names and click targets over it, a health badge on the meeting place, each backup relay and each host, and the readout of the selected node |

Frames never touch the DOM:
`cameras::pump` → `FrameSlot` → `VideoPaintSource` → vello.

`cargo test` runs the unit tests; the pure modules (`hotkeys.rs`, `name.rs`, `subrooms.rs`, `recent.rs`, `rates.rs`, `net/quality.rs`, `net/health.rs`,
`camera/paint/fit.rs`, `audio/boost.rs`, `audio/catchup.rs`, `audio/voice.rs`, `audio/segment.rs`, `components/layout.rs`,
`update/release.rs`, `update/verify.rs`, `net/door.rs`, `net/backup.rs`, `net/moves.rs`, `net/price.rs`, `net/arrival.rs`, `net/web.rs`, `net/grace.rs`, `web_layout.rs`, `who.rs`, `tools/wire.rs`, `tools/backlog.rs`, `tools/cli.rs`, `transcribe/cli.rs`, `transcribe/models.rs`, `transcribe/queue.rs`, `transcribe/doubt.rs`, `transcript.rs`) are where
logic that can be tested without a window belongs.
