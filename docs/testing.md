# Flags for testing

These are for running vdr from a script or beside a real call.
[`AGENTS.md`](../AGENTS.md) has the rest of what a test run needs to know;
the module docs in `app/src/args.rs` list every flag.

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

## Moving a call between the relay and hosts

- `--move-calls` turns on the *Move the call* switch for that run, unsaved.
  Start every instance with it.
- `--bounce <secs>`, on one of them, moves the call round the relay and each
  host it knows every so often (10 seconds at least, 30 if no number is
  given).
- `--move-call relay|<host id>` moves it once, as the join starts.

Each move is logged, and each viewer logs `<id> left` and `<id> back after N
ms` for a tile that went and came back.

## Routes and the spare route

- `--show-routes` turns on the host borders for that run without saving it.
  Each viewer logs `<id> now arrives …` whenever someone's route changes,
  whether or not the borders are on, and, with them on, `[tile] <id> carries
  the call for us now` when a border turns bright (and `no longer` when it
  fades).
- `--no-spare-route` (or `--spare-route`) turns the *Keep a spare route*
  switch off (or on) for that run without saving it, to compare the two. With
  it on, the log says where the spare is (`a spare offer on host <id>`) and
  when it takes over (`the spare on host <id> now carries our media`).

## Backup relays

- A backup added or removed on the Topology tab during a call is logged by
  its tag alone, never its link: `added backup <8 hex> to this room`, then
  `dialling backup <8 hex>, added here`; `removed backup <8 hex> from this
  room`, then `hanging up backup <8 hex>: removed here`.
- `--no-announced-backups` (or `--announced-backups`) sets, for that run
  without saving it, whether backup relays others in the room announce are
  used. Backups from a link are used either way.
- A backup learned from someone's presence is logged by tag and short id:
  `<id> announces backup <8 hex>` once per link per join, then `using backup
  <8 hex> announced by <short id>` (or `not using …: this room has 4 backup
  relays already`), then `dialling backup <8 hex>, added here`. Our own
  announcement shows as `, announcing N backup relay(s)` on the `now camera
  …` line. `grep -c jwt` on the log stays 0.
