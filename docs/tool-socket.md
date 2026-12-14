# The transcript, for another program

With *Let programs read the
transcript* on (Settings, *Experimental*, off by default) and transcription
running, vdr serves a socket, `tools.sock` in its data folder, through which a
program on this computer can follow what is transcribed and post text back.
vdr knows nothing about what the program does: it hands out lines and shows
what it is given. A post is shown only to you, as a marked row in the
transcript panel with the program's name, and is written to the call's
transcript file with every line starting `>> `, so it is never mistaken for
speech. Nothing a program posts goes to the call, to anyone else, or anywhere
near the audio. The socket is usable only by your user and is served only while
the switch is on and transcription runs. A post is refused unless you are in a
call.

## From a shell

Two commands use it, with no window:

```sh
vdr --follow                       # the last 2 minutes, then every new line, as JSON lines, until vdr stops
vdr --follow --back 5m             # from 5 minutes back (90, 90s, 2m, 1m30s; at most 10m; 0 for none)
vdr --post 'Checked: the build is green.' --as kepler
some-command | vdr --post - --as kepler   # the text from standard input
```

`--profile <dir>` reaches the vdr started with that `--profile`. An
`--ephemeral` vdr cannot be reached (its folder is its own), so a test
instance that a script talks to is started with `--profile`. `--follow` prints
exactly what the socket sends, one object a line, and flushes each. Like
`--who`, neither writes the app's log; errors go to stderr. The exit status:

| Status | Meaning |
|---|---|
| `0` | the post was shown (or `--follow`'s output was closed by whoever read it) |
| `1` | no vdr serves the socket for that data folder, or it stopped while being followed |
| `2` | bad arguments, or a post over 8 KB |
| `3` | vdr refused the post; the reason is on stderr (for example, not in a call) |

## The socket itself

A program can also connect to the socket itself: it is a Unix domain socket
speaking JSON, one object per line, both ways. vdr speaks first, with
`{"type":"hello","protocol":1,"version":"0.8.0"}`; the program then sends one
request:

```json
{"type":"follow","back_ms":120000}
{"type":"post","text":"line one\nline two","as":"kepler"}
```

`back_ms` is optional (2 minutes by default, at most 10). A follow is sent the
lines and posts from that far back (never from before the call started), in
the order they were said, then `{"type":"caught_up"}`, then each new one as it
comes. Something said:

```json
{"type":"line","started":"2026-12-11T21:03:31.250Z","started_ms":1796...,"length_ms":2140,"id":"<64 hex>","own":false,"name":"Ada","label":"Ada","text":"shall we start"}
```

and a post, yours or another program's, as a type of its own, so a program can
ignore what it posted and never trigger on itself:

```json
{"type":"post","at":"2026-12-11T21:03:40.002Z","at_ms":1796...,"tool":"kepler","text":"line one\nline two"}
```

| Field | Meaning |
|---|---|
| `started`, `at` | when the speech began, or the post arrived: RFC 3339 in UTC, to the millisecond |
| `started_ms`, `at_ms` | the same, as milliseconds since the Unix epoch |
| `length_ms` | how long the speech lasted |
| `id` | the speaker's endpoint id; yours for your own lines |
| `own` | whether you said it |
| `name` | the name they gave, cleaned, or `null` |
| `label` | what the panel shows: the name, `You`, or the first 8 characters of the id |
| `tool` | the name the program posted with, cleaned like a display name, or `null` |

## Things to know when writing a program

Lines are sent as they are transcribed, which is not always the order they
were said: a long turn arrives after a shorter reply that started later. Sort
by `started_ms` if the order matters. A post's text is cleaned (control
characters other than newlines removed) and at most 8 KB. A post is answered
with `{"type":"ok"}`, and anything refused with
`{"type":"error","error":"<code>","message":"<in words>"}`, where the code is
one of `bad_request`, `unknown_type`, `too_long`, `empty` and `not_in_call`;
then vdr closes the connection. A follower that stops reading falls behind and
is disconnected, so it never slows the call. New message types and fields may
be added, and unknown request fields are ignored: ignore what you do not know.
Existing names and meanings stay.
