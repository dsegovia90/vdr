# `vdr --who`: who is in a room, without joining it

`vdr --who <room>` connects to the
room's relay, reads who is there, prints it and exits. It opens no window, no
camera, no microphone and no speaker, and nobody in the room sees it: it
publishes nothing, so no app shows it joining or leaving. It is meant for
scripts and status-bar plugins.

```sh
vdr --who 'https://relay.example.com/team?jwt=<token>'   # a room URL, as --relay takes
vdr --who team                    # a room by its name in your recent rooms
vdr --who team@relay.example.com  # the same, when two relays have a room called team
vdr --who team --json             # one JSON object instead of lines
vdr --who team --timeout 10       # give up after 10 s instead of 5
```

## Naming the room

A name is looked up in `rooms.json` (read, never written), so a plugin needs
no token in its own config: exactly, then ignoring case, and as
`name@host` (the host as the recent rooms list shows it) where one name is
on two relays. An unknown or ambiguous name is an error that lists your
recent rooms by name and host, never by link. `--profile <dir>` reads that
folder's `rooms.json` instead.

## Output

The output goes to stdout and nothing else does; errors and logs go to
stderr (`RUST_LOG` as usual; only errors by default), and nothing is written
to the app's log file. By default it is a count, then one person a line,
their display name or, without one, the first 8 characters of their id:

```
3 people
Ana
Bo
3f9a2b1c
```

With `--json`, one line holding one object:

```json
{"count":2,"people":[{"id":"<64 hex>","name":"Ana","camera":true,"mic":false,"sharing":false,"subroom":"Kitchen","hosting":false},{"id":"<64 hex>","name":null,"camera":null,"mic":null,"sharing":null,"subroom":null,"hosting":null}]}
```

| Field | Meaning |
|---|---|
| `count` | how many people are in the room |
| `people[].id` | their endpoint id, 64 hex characters: the one thing that identifies them |
| `people[].name` | the name they gave, cleaned as a tile shows it, or `null` for none |
| `people[].camera`, `.mic` | whether their camera and microphone are on, by their own choice |
| `people[].sharing` | whether they are sharing a screen |
| `people[].subroom` | the subroom they are in, or `null` for the main room |
| `people[].hosting` | whether they host the room for when the relay is down |

Names are what people call themselves, not who they are: two people can give
the same name, and the id is what tells them apart. Each fact is `null` when
that person's presence did not arrive in time (someone on an older build, or
a slow link); they are still counted. People are listed by name, then id.
New fields may be added; existing ones keep their names and meanings.

## When it answers, and the exit status

It waits until the set of people has been unchanged for a second and
everyone's details have arrived (or 2.5 seconds unchanged with some still
missing), within the `--timeout` (5 seconds by default, at most 120). An
empty room is an answer, `0 people`. The exit status says how it went:

| Status | Meaning |
|---|---|
| `0` | the room was read (possibly empty) |
| `1` | could not tell: the relay could not be reached, refused the link, or did not answer in time. Nothing is printed on stdout, so this is never mistaken for an empty room |
| `2` | bad arguments: an unknown flag, a link that is not a room URL, a name that is not one of your recent rooms or is more than one, or a room hosted by a person |

## What it will not read

It reads the relay only. A room hosted by a person (`--host`, or a link with
`door=`) is refused with status 2, because the host's app counts every
connection as a guest, on its Network tab and its own tile, so it would be
seen. For the same reason it does not fall back to a room's saved hosts when
the relay is down: that run answers `1`. Nor does it dial, keep or print a
room's backup relays, saved or announced in someone's presence. Over `http(s)` it needs no key; over
`iroh://` it uses a fresh random key for that run, never your app's.
