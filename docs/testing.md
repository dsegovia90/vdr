# Flags for testing

These are for running vdr from a script or beside a real call.
[`AGENTS.md`](../AGENTS.md) has the rest of what a test run needs to know;
the module docs in `app/src/args.rs` list every flag.

## A relay on this machine

`just relay` builds this repository's relay (`relay/`, the `vdr-relay`
binary: moq-relay with a peer-to-peer listener) and runs it with
`relay/localhost.toml`: QUIC on UDP 4443, the certificate's fingerprint and
WebSocket on TCP 4443, a self-signed certificate, and every room open to
anyone. Join with `--relay http://localhost:4443/<room>` (`just local
<room>` does), or with `iroh://<id>/<room>` using the id it prints on start
(`peer-to-peer id …`). Its peer-to-peer key is `relay/dev.key`
(gitignored), made on the first run, so the id stays the same. `just relay
4450` runs it on another port.

`vdr-relay --help` lists every flag. The config file is moq-relay 0.22's own
format: a key it does not know stops it at startup, and the empty prefix
(`public = ""`), not `"**"`, opens every path.

**With tokens.** moq-relay 0.22 checks no tokens itself: it asks an auth
server about each session. Install moq-cli 0.22, whose `moq` has the server
and the token tool (a few minutes to build; `--no-default-features` leaves
out the media back ends it does not need here; the auth server of older
moq-cli releases is refused by this relay):

```sh
cargo install moq-cli --version 0.22.4 --locked --no-default-features
moq auth generate --out root.jwk                  # once
moq auth serve --listen 127.0.0.1:4440 --key root.jwk
```

Copy `relay/localhost.toml` and replace `public = ""` with `url =
"http://127.0.0.1:4440"` (a relay takes one or the other, never both), run
`app/target/release/vdr-relay <copy>` (after `just relay` has built it once),
and sign a token for a room:

```sh
moq auth sign --key root.jwk --root <room> --publish "" --subscribe ""
```

Join with `http://localhost:4443/<room>?jwt=<token>`. A wrong or missing
token is refused at once.

**The tests that need a real relay** are ignored by default. They start
`vdr-relay` processes on loopback ports of their own, and the token test also
runs `moq auth serve`:

```sh
cd app && cargo build --release -p vdr-relay
VDR_TEST_RELAY_BIN=$PWD/target/release/vdr-relay VDR_TEST_MOQ_BIN=$(which moq) \
  cargo test -- --ignored --test-threads=1 --nocapture real_relay on_our_relay
```

Each relay's config and log are in the system temp folder under
`vdr-test-relay-<port>/`. A relay told to stop drains its sessions and exits
only at its ten-second deadline, so these tests are slow.

## Several instances on one machine

To run several without touching the machine's camera or audio, give each a
throwaway identity and leave the devices closed:

```sh
vdr --ephemeral --camera-off --no-audio …
```

- `--no-audio` opens neither the microphone nor the speaker.
- `--name <name>` gives a run a display name without saving it, so the
  windows can be told apart.
- `--profile <dir>` instead of `--ephemeral`, for a test that must survive a
  restart: the instance keeps its own folder (settings, rooms, log and key)
  there, never the real one, and never updates itself.

## Video without a camera

Add `--test-pattern` to send real, moving video: a generated 640x360 picture
at 30 fps (a sliding colour field, a white block crossing it, and the frame
number in the corner) goes in where the camera's frames would, so the
encoder, rate control, publishing and your own tile all run as with a camera,
and no camera is listed or opened. With `--camera-off` too it starts switched
off, and the camera button turns it on.

With `--stats <file>`, the sender's `"link": true` line carries
`camera_sent_fps`, `camera_sent_kbps` and `camera_cap_kbps`, and each
viewer's line for that sender (`"peer": <id>`) carries the received `fps` and
`camera`.

Each viewer's line also carries what the node verdicts in the viewer's own
`"link": true` line (`nodes`) are made of on its side: `q`, its own view of
that sender as the connection report has it (`good`, `held`, `poor` or
`unknown`; `null` with the report switched off or before the first view),
and `node`, the node that sender's media reaches it through (`relay`, a
backup's `relay:<8 hex>` tag or a host's id, as `nodes` names them; `null`
when it comes straight from them or the route is not read yet).

## Moving a call between the relay and hosts

- `--move-calls` turns on the *Move the call* switch for that run, unsaved.
  Start every instance with it.
- `--bounce <secs>`, on one of them, moves the call round the relay and each
  host it knows every so often (10 seconds at least, 30 if no number is
  given).
- `--move-call relay|<host id>` moves it once, as the join starts.

Each move is logged, and each viewer logs `<id> left` and `<id> back after N
ms` for a tile that went and came back.

## Routes and the spare

- `--show-routes` turns on the host borders for that run without saving it.
  Each viewer logs `<id> now arrives …` whenever someone's route changes,
  whether or not the borders are on, and, with them on, `[tile] <id> carries
  the call for us now` when a border turns bright (and `no longer` when it
  fades).
- The spare is always kept. The log says where it is (`a spare offer on
  host <id>`, `a spare offer on backup <8 hex>`) and when it takes over (`the
  spare on host <id> now carries our media`). It never goes to a backup
  known only from someone's presence.

## Backup relays

- A backup added or removed on the Topology tab during a call is logged by
  its tag alone, never its link: `added backup <8 hex> to this room`, then
  `dialling backup <8 hex>`; `removed backup <8 hex> from this
  room`, then `hanging up backup <8 hex>: removed here`.
- `--no-announced-backups` (or `--announced-backups`) sets, for that run
  without saving it, whether backup relays others in the room announce are
  used. Backups from a link are used either way.
- A backup learned from someone's presence is logged by tag and short id:
  `<id> announces backup <8 hex>` once per link per join, then `using backup
  <8 hex> announced by <short id>` (or `not using …: this room has 4 backup
  relays already`), then `dialling backup <8 hex>`. Our own
  announcement shows as `, announcing N backup relay(s)` on the `now camera
  …` line. `grep -c jwt` on the log stays 0.
