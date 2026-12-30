# vdr

[![CI](https://github.com/dsegovia90/vdr/actions/workflows/ci.yml/badge.svg)](https://github.com/dsegovia90/vdr/actions/workflows/ci.yml)

A video room that a small team leaves open all day.

Cameras stay on, the way desks in one office are in view of each other, so
you can see whether someone is around, lean over and ask a thing, or step
into a side room together for a conversation that does not pull everyone else
in. The main room is where light work and the start of the day happen; when
someone needs to concentrate they move to a subroom of their own, and the
team reads that as "heads down", not as gone.

It was built by a developer team for its own use.

- **No hosted service.** Each team runs its own relay
  ([guide below](#running-your-own-relay)). Two people can also call each
  other directly, with nothing to set up.
- **Not a monitoring tool.** Nothing is recorded, nothing is stored on the
  relay, and there is no history, status log or screenshot anywhere: what
  anyone can see is what they would see standing in the room, and only while
  they are in it.
- **Yours to turn down.** Camera and microphone are yours to turn off, and
  how loud everyone outside your subroom is, is yours to set.

The project is pre-1.0; expect things to change.

## Contents

- [Get it](#get-it)
- [Try it in two minutes](#try-it-in-two-minutes)
- [How a call connects](#how-a-call-connects)
- [In a call](#in-a-call)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Settings](#settings)
- [Updates](#updates)
- [For scripts and other programs](#for-scripts-and-other-programs)
- [Running your own relay](#running-your-own-relay)
- [Platforms](#platforms)
- [Building and running](#building-and-running)
- [Builds and releases](#builds-and-releases)
- [Contributing](#contributing)
- [Built with AI](#built-with-ai)
- [How it is built](#how-it-is-built)

More detail lives in [`docs/`](docs/):
[settings, tab by tab](docs/settings.md) ·
[`vdr --who`](docs/who.md) ·
[the transcript, for another program](docs/tool-socket.md) ·
[flags for testing](docs/testing.md)

## Get it

Download the latest build from the
[Releases page](https://github.com/dsegovia90/vdr/releases): one zip for
macOS (Apple Silicon and Intel), one tarball for Linux x86_64. The binary is
`vdr`.

- **macOS.** Move `Vdr.app` to Applications. The first time, right-click it
  and choose *Open*, then *Open* again
  ([why](#builds-and-releases)).
- **Linux.** Unpack the tarball and run `./vdr` from the unpacked folder.

[`deploy/client/JOINING.md`](deploy/client/JOINING.md), inside both archives,
is the page for someone who was sent a build and a link.

## Try it in two minutes

A direct call needs no relay:

1. Run vdr on two machines.
2. Copy the key from one window into the field at the top of the other.
3. Connect. You are on a call.

On one machine, start the second copy with `--ephemeral`, which gives it a
key of its own: two copies otherwise share one key, and vdr refuses to dial
itself. `--camera` picks a different camera for it, and `--no-audio` keeps
the two from hearing each other through the same speaker and microphone.

## How a call connects

There are three ways. Whichever you use, paste the room URL or key into the
field at the top of the window, or pass it on the command line
(`--relay <url>`, `--dial <key>`, `--listen`, `--host <room>`; the module
docs in `app/src/args.rs` list the rest).

### Through a relay, as a room

The everyday mode. Everyone connects to the same MoQ relay, and the URL's
path names the room. Each participant sends once and the relay fans out, so a
room holds as many people as the relay's bandwidth allows.

| Room URL | For |
|---|---|
| `https://relay.example.com:4443/<room>` | a relay with a real certificate |
| `iroh://<relay-endpoint-id>/<room>` | a relay with iroh enabled, reached by its key |
| `http://localhost:4443/<room>` | a local development relay (the client fetches and pins its self-signed certificate) |

A relay that requires tokens takes one as `…/<room>?jwt=<token>`.

A room link can also name backup relays, each with its own token: the app
dials them beside the room's relay and carries on through the first one when
the relay is down, returning once it is back. During a call in a room, the
Topology tab in the settings window lists them, adds one from a pasted link,
removes one, and copies the room's invite with them in it; a change reaches
the running call at once. Members also tell each other the backups that work
for them, so someone who joined with an older link picks them up during the
call; the Topology tab can turn that off (see `docs/settings.md` for what it
exposes).

An `iroh://` relay needs no certificate, no DNS name and no open port: it
works from behind a home router. Everyone finds the relay through iroh's
public relay servers and then talks to it directly where NAT allows; where it
does not, iroh carries that person's traffic through those servers instead,
today without telling you.

### Directly, over iroh

For two people with no relay of their own. Each instance has a key: one side
waits, the other pastes that key and connects.

The two machines find each other and punch through NAT with the help of
[iroh](https://iroh.computer)'s public relay servers, then talk directly.
Today, if no direct path can be made, iroh carries the call through those
servers instead.

### Hosted by one of you (experimental)

For a room with no relay at all. One person runs `vdr --host <room>`, and
their app becomes the room's meeting place. It prints an invite to the
terminal, once:

```sh
vdr --host team
# Hosting team. Guests join with:
#   vdr --relay 'iroh://<host key>/team?door=<secret>'
```

Guests join with that link like any room (`--relay`, or paste it into the
field), and see and hear each other through the host, who is in the room too.

- The `door` is a random secret made fresh each time the host starts, so each
  start needs a new invite. A dial without it, with the wrong one, or for
  another room is turned away.
- The invite is printed to the terminal and never written to the log, so
  start the host from a terminal.
- Everything everyone sends passes through the host's upload, so it suits a
  few people. When the host leaves, the room ends for everyone.
- Hosts are not announced or remembered yet, and the room name is letters,
  digits, `-`, `_` and `.`.

### Recent rooms

Rooms you have joined are listed under the field while you are not in a call,
newest first, with one-click *Join*. Pin one to keep it at the top; otherwise
the ten most recent are kept. Remove an entry with its ×.

They are stored on your machine only, in `rooms.json` in the data folder,
**including any access token in the room's link**, so that rejoining needs no
pasting. The file is readable only by your user, and the token is never shown
or logged. Delete the file to forget them all. Direct calls by key are not
remembered.

## In a call

### Subrooms

Subrooms are how you step aside without leaving. Two people who want to talk
open one and go in, and the rest of the room still hears them faintly; one
person goes in alone to work undisturbed, and anyone can pop in with a
question and out again.

- The menu beside Leave lists the open subrooms and who is in each. One click
  joins one, *New subroom* opens another (they are named after rooms of a
  house), *Back to main* leaves.
- A subroom exists while someone is in it; nobody creates or closes it.
- The same menu has the **"Everyone outside my subroom"** volume: people
  outside your subroom are still heard at the level you set there, from muted
  up to full, and it is remembered across launches.
- Tiles are grouped under their subroom's label and the ones outside yours
  are dimmed.

### A person's menu

A person's name under their tile (or their short id, if they have not set a
name) is a menu: set how loud they are, join their subroom, invite them to
yours, or ask them to mute.

- **Volume** goes from 0% to 200% (100% is the default, and *Reset* returns
  to it), on a scale meant to match the ear: 50% sounds about half as loud
  and 200% about twice. It changes only what you hear, and is remembered for
  that person across calls and launches.
- **An invite** shows up in the other person's subroom menu as a one-click
  *Join*; it never moves anyone.
- **A mute** runs their own mute, so they see it and can unmute.
- When they have a name, the menu also shows their short id, so two people
  with the same name can be told apart.

### Screen sharing

Share from the bar; a shared screen is one more tile in the room, beside the
sharer's camera.

- **Sharpen**, beside the Share button while you share, lets a large screen
  (1080p and up) use up to 6 Mbps of upload instead of 2.5, for crisper text.
  Press it again to go back. Every share starts without it.
- **On Wayland** your desktop's own picker chooses the screen each time you
  press Share. *Change screen* beside it, while you share, opens that picker
  again; the room keeps seeing the current screen until you pick another, and
  cancelling the picker changes nothing.

### Mute and camera

Both are in the bar, and shown on your tile to the room.

Muting closes the microphone, which switches a Bluetooth headset between call
sound and music sound each time. *Keep the microphone open while muted*
(Settings, *Profile*) stops that: the sound then stays call quality and the
microphone indicator stays on while you are muted, though nothing is sent.

## Keyboard shortcuts

| Action | macOS | Linux |
|---|---|---|
| Toggle microphone | `m` | `m` |
| Toggle camera | `v` | `v` |
| Share screen (stops a share, or opens the list) | `s` | `s` |
| Compact view (only your room, edge to edge; again to go back) | `c` | `c` |
| Leave or cancel the call | `cmd+shift+l` | `ctrl+shift+l` |
| Open settings | `cmd+,` | `ctrl+,` |

Shortcuts work while the vdr window is in front, and pause while you type in
a text field or have the settings open. Esc closes the settings or an open
menu, and cannot be rebound.

Change them in the settings' *Keyboard* tab, or by hand in `settings.json`
([format](docs/settings.md#keyboard)).

## Settings

The gear at the right of the bar opens the settings (also Cmd+, on macOS,
Ctrl+, elsewhere). [docs/settings.md](docs/settings.md) goes through every
tab; in short:

| Tab | What is there |
|---|---|
| *Profile* | your display name, shown under your video in place of your short id. Names are not verified: anyone can choose any name. Also *Keep the microphone open while muted*, for Bluetooth headsets |
| *Keyboard* | the shortcuts, and changing them |
| *Updates* | checking for and installing a newer release ([below](#updates)) |
| *Network* | charts of what your camera and share sent against what the link can carry, and the *Connection report*: signal bars on each video, and who gets what from whom |
| *Topology* | a map of the room (relays, people, and which way media travels on each link), and the switches for what a room does without its relay |
| *Experimental* | a switch per feature still being tried out: *Transcribe calls*, and *Let programs read the transcript* |
| *About* | the version and where the log is, which is what to send after a call that went wrong |

## Updates

Shortly after it starts, and once a day after that, vdr asks GitHub whether
there is a newer release. When there is, a dot shows on the gear and on the
*Updates* tab, and a banner above the connect field says so outside a call
(*Dismiss* hides it until a still newer release). That is all a check does. Nothing is downloaded until you press *Update and restart* in the
*Updates* tab, which downloads the release, checks it, replaces the app and
restarts it. It cannot be pressed during a call. *Check now* checks at once,
and a switch turns the automatic check off.

Releases are signed. Before anything is unpacked, vdr checks the release's
signature against a key built into the app and the download's checksum
against the signed list, and refuses a package that does not match.

vdr replaces itself only where it was installed from a release: on macOS a
`Vdr.app` you can write to (not one opened straight from Downloads or a disk
image; move it to Applications first), on Linux the folder the tarball
unpacked to. Anywhere else the tab says why and gives the release page, and
on Linux it can still download and check the package for you to install by
hand.

## For scripts and other programs

Two interfaces are meant for other programs. Each has its own page with the
output format, the fields and the exit codes.

**Who is in a room, without joining it.** `vdr --who <room>` connects to the
room's relay, reads who is there, prints it and exits. It opens no window, no
camera, no microphone and no speaker, and nobody in the room sees it. It is
meant for scripts and status-bar plugins.

```sh
vdr --who team          # a room by its name in your recent rooms
vdr --who team --json   # one JSON object instead of lines
```

→ [docs/who.md](docs/who.md)

**The transcript, for another program (experimental).** With *Let programs
read the transcript* on and transcription running, a program on this computer
can follow what is transcribed and post text back. A post is shown only to
you, in the transcript panel; nothing a program posts goes to the call, to
anyone else, or anywhere near the audio.

```sh
vdr --follow                                        # every line, as JSON lines
vdr --post 'Checked: the build is green.' --as kepler
```

→ [docs/tool-socket.md](docs/tool-socket.md)

## Running your own relay

Rooms use the stock `moq-relay` from <https://github.com/moq-dev/moq>. Install
the releases this app is tested against:

```sh
cargo install moq-relay --version 0.17.19 --locked
cargo install moq-cli --version 0.14.19 --locked        # `moq auth serve`, for tokens
cargo install moq-token-cli --version 0.5.46 --locked   # `moq-token`, to make them
```

moq-relay 0.22 and later have no iroh transport and serve `https://` rooms
only, so 0.17.19 with these two tools is the pairing the app is tested
against. With it the app speaks moq-lite-06, which carries the route prices
the standby copy of your video relies on. moq-relay 0.14 read a different config file
(`[server]` where 0.17 has `[listen]`, and tokens checked by the relay
itself), and each version refuses the other's.

A minimal `relay.toml`:

```toml
[listen]
bind = "[::]:4443"                  # UDP: QUIC only
tls.cert = "/path/to/fullchain.pem" # a certificate for the relay's hostname
tls.key = "/path/to/privkey.pem"

[auth]
public = "**"                       # anyone may join any room; see below for tokens

[iroh]
enabled = true                  # also accept iroh:// rooms
secret = "iroh-secret.key"      # created on first run; keeps the relay's
                                # endpoint id stable. To pre-create it, write
                                # 64 hex chars with no newline at the end
                                # (printf, not echo), readable only by you
bind_v4 = "0.0.0.0:4444"        # optional: a fixed UDP port you can forward, so
                                # peers reach the relay directly without hole punching
```

```sh
moq-relay relay.toml
```

`public` takes room patterns, and `**` is every room. An empty `public = ""`,
which 0.14 read as "everything", stops 0.17 at startup, and so does a
relay with no `[auth]` at all.

The relay logs its iroh key at startup (`iroh listening endpoint_id=…`); that is
the `<relay-endpoint-id>` in an `iroh://` room URL.

For a quick local relay with a self-signed certificate, swap the two `tls`
lines for `tls.generate = ["localhost"]` and add the web listener the app
fetches the certificate's fingerprint from; join it with
`http://localhost:4443/<room>`:

```toml
[web.http]
listen = "[::]:4443"                # TCP, beside QUIC's UDP on the same port
```

For development, `just relay` builds and runs this repository's own relay
(`relay/`, binary `vdr-relay`) on `localhost:4443`, self-signed and anonymous;
[docs/testing.md](docs/testing.md#a-relay-on-this-machine) says how, with
tokens too.

**Tokens.** To keep a relay private, replace `public` with the address of an
auth service, which checks each connection's token for the relay. The
service is `moq auth serve`, and the token tool is `moq-token` (both
installed above):

```sh
moq-token generate --out root.jwk                 # once; keep it secret
moq auth serve --listen 127.0.0.1:4440 --key root.jwk
```

```toml
[auth]
url = "http://127.0.0.1:4440"
```

The auth service has no authentication of its own, so keep it on loopback:
it refuses another address unless given `--listen-public`, and the relay
takes an `http://` auth address only on a loopback host. Two terminals, one
for each of `moq auth serve` and `moq-relay relay.toml`, are enough to try it
out; a real deployment runs both as services.

Make a token for a room:

```sh
moq-token sign --key root.jwk --root <room> --publish "" --subscribe "" \
  --expires $(( $(date +%s) + 7 * 86400 ))        # a week in <room>
```

Join with `https://relay.example.com:4443/<room>?jwt=<token>`. Anyone holding
that URL can join the room until the token expires. A connection without a
valid token is refused at once over `https://` (on 0.14 it took about 30
seconds); over `iroh://` the app tries again for a few seconds first.

Make tokens with `moq-token`, not `moq auth sign`: given the same
`--publish "" --subscribe ""`, its token joins but can neither send nor see
anyone.

## Platforms

- **macOS** (Apple Silicon and Intel). The camera, microphone and
  screen-recording permissions are requested by the bundled app; its
  `Info.plist` keys come from `app/Dioxus.toml`.
- **Linux** (X11 and Wayland). Build it on Linux, it cannot be cross-built:
  `deploy/client/build-linux.sh` on the machine itself, or
  `deploy/client/build-linux-portable.sh` in an Ubuntu 22.04 container with
  podman for a binary that runs on older distributions (`just package-linux`
  runs that over ssh on `LINUX_HOST`). Release packages are built by CI; see
  "Builds and releases" above. Runtime needs ALSA, PipeWire, and Vulkan.
  Screen sharing on Wayland goes through xdg-desktop-portal with your
  desktop's backend, and needs the `wayland-share` feature, which the package
  scripts turn on.

Video uses the hardware encoder where there is one (VideoToolbox on macOS,
VA-API or NVENC on Linux). The software fallback is Cisco's openh264, compiled
from source into the binary; if you redistribute builds, H.264 patent licensing
is your responsibility.

## Building and running

The crate is in `app/`; `app/README.md` has the developer notes (styling, the
video paint path, renderer quirks). You need:

- a Rust toolchain;
- CMake (the speech-to-text library is C++ built from source):
  `brew install cmake` on a Mac, `deploy/client/linux-deps.sh` on Linux;
- the Dioxus CLI.

```sh
cargo install dioxus-cli --version 0.7.10 --locked
cd app
dx serve --renderer native                       # hot-reloading debug window
dx serve --renderer native --args="--loopback"   # camera -> H.264 -> screen, no network
```

Three things to know:

- **Run it with `dx`, not `cargo run`.** The stylesheet only resolves inside
  a dx bundle, and `cargo run` comes up unstyled. `cargo clippy` and
  `cargo test` work as usual.
- **Measure on a release build.** A debug build encodes far too slowly to
  tell you anything about performance.
- **`just` lists the common commands** from the root `justfile`: `just build`
  for a release bundle, `just loopback`, `just relay` for a local relay (our
  own, from `relay/`), and `just package-mac` for a zip of the macOS app.

To run several instances on one machine without touching its camera or
audio: `vdr --ephemeral --camera-off --no-audio …`.
[docs/testing.md](docs/testing.md) has that and the other flags for testing:
a generated test pattern in place of a camera, moving a call between the
relay and hosts, and the route logs.

## Builds and releases

Every pull request and every push to `master` runs CI
(`.github/workflows/ci.yml`): `cargo clippy` with warnings as errors and
`cargo test`, on Ubuntu 22.04 and macOS, and a check that
`THIRD_PARTY_LICENSES` still matches `Cargo.lock` (`just notices` regenerates
it).

Releases are built by `.github/workflows/release.yml`, from the same scripts
as a local package (`deploy/client/package-macos.sh` and
`deploy/client/build-linux.sh`). To cut one:

1. Set `version` in `app/Cargo.toml` to the new version, and merge that.
2. Tag the merge commit and push the tag:
   `git tag v0.2.0 && git push origin v0.2.0`.

The workflow refuses a tag that does not match `app/Cargo.toml`, then builds
`vdr-macos-universal-<tag>.zip` (Apple Silicon and Intel in one app) and
`vdr-linux-x86_64-<tag>.tar.gz` (built on Ubuntu 22.04, so it runs on that
and newer distributions) and attaches both to a GitHub Release with notes
generated from the merged pull requests. Downloads are on the
[Releases page](https://github.com/dsegovia90/vdr/releases).

To get packages without a release, use *Run workflow* on the Release workflow
in the Actions tab: both archives are attached to that run as artifacts. A pull
request that changes the workflow or `deploy/client/` builds them the same way.
Those builds are not signed with the release keys: the macOS app is signed ad
hoc and `SHA256SUMS` comes without a signature. Only a tag's run signs.

The macOS app is signed with the project's own certificate, not with an Apple
Developer ID. That keeps its camera, microphone and screen permissions across
updates, but macOS still does not know the publisher, so it will
not open it with a double-click the first time: right-click `Vdr.app`, choose
*Open*, then *Open* again. If macOS calls it "damaged", run
`xattr -dr com.apple.quarantine /Applications/Vdr.app` once.
`deploy/client/JOINING.md`, inside both archives, says the same for whoever
receives a build.

## Contributing

Changes come in as pull requests against `master`. [`AGENTS.md`](AGENTS.md) is
the working guide to this codebase: how to run and test it, which dependency
pins are load-bearing and why, and what a pull request should say. It is
written so that a coding agent can be pointed at it, and it reads the same for
a person.

## Built with AI

Most of this code was written by AI coding agents, directed and reviewed by a
person. [`AGENTS.md`](AGENTS.md) is the guide they work from. Every change is
a pull request that passes CI, and anything that changes behaviour is tried
by hand before it merges.

We think that is a reasonable way to build this app in particular, because
of how little a mistake in it can reach:

- **A call is ephemeral.** Nothing is recorded and nothing is stored on the
  relay. When you leave, what was said and shown is gone.
- **There is almost no data to keep.** vdr saves your settings, your recent
  rooms and a log, all on your own machine. The one thing it can keep of a
  call is a transcript, only if you turn transcription on, and that is a file
  on your machine that is sent nowhere.
- **There are no servers of ours to expose.** No hosted service, no accounts,
  no backend. A team's relay is the stock `moq-relay`, which is not this
  project's code.

That is a judgement about what a fault could cost, not a claim that there are
none. vdr still opens your camera and microphone and talks to the network, so
read the code, or run it only with people you trust, as you would any
pre-1.0 project.

## How it is built

Written in Rust. The UI is [Dioxus](https://dioxuslabs.com) 0.7 on
dioxus-native ([Blitz](https://github.com/DioxusLabs/blitz): Stylo for CSS,
Vello for painting), with no webview and no JavaScript engine. Media goes
over [MoQ](https://github.com/moq-dev/moq) on QUIC: H.264 video, Opus audio
with echo cancellation, and screen sharing.

The MoQ crates are pinned to exact versions, and two of them are vendored with fixes
under `app/vendor/` (each has a `PATCH.md`).
