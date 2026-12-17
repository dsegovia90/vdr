# The settings window, tab by tab

The gear at the right of the bar opens the settings (also Cmd+, on macOS,
Ctrl+, elsewhere). Esc closes it.

- [Profile](#profile)
- [Keyboard](#keyboard)
- [Updates](#updates)
- [Network](#network)
- [Topology](#topology)
- [Experimental](#experimental)
- [About](#about)

## Profile

Sets your display name, shown under your video to everyone in the call in
place of your short id. A change reaches a call you are already in.

Names are not verified: anyone can choose any name, and two people can choose
the same one.

### Compact view

*Show my own tile in compact view*, off by default. Compact view shows only
the people in your room, edge to edge; with the switch on, your own camera is
one of the tiles.

### Microphone

*Keep the microphone open while muted*, off by default, is for Bluetooth
headsets. Muting normally closes the microphone, and a headset switches
between call sound and music sound each time it opens or closes, a few
seconds each way. With the switch on the microphone stays open for the whole
call and nothing is sent while you are muted, so the headset stays on call
sound: no switching, at the price of call-quality sound throughout and your
computer's microphone indicator staying on while you are muted.

## Keyboard

Lists the shortcuts and changes them: click a key, then press the new one.
Backspace removes it, Esc gives up. The defaults are in the
[README](../README.md#keyboard-shortcuts).

Changed shortcuts are saved in `settings.json` in the data folder (shown in
*About*) under `hotkeys`, by action, and only the ones you changed:

```json
"hotkeys": {
  "toggle_mic": "ctrl+alt+m",
  "share_screen": ""
}
```

- An empty string means no key.
- The actions are `toggle_mic`, `toggle_camera`, `share_screen`,
  `compact_view`, `leave` and `open_settings`.
- A key is written in lowercase, modifiers first (`cmd`, `ctrl`, `alt`,
  `shift`) joined by `+`, with named keys such as `space`, `enter`, `left`,
  `f5` and `plus`.
- An entry that does not parse is ignored and that action keeps its default.

## Updates

See [Updates](../README.md#updates) in the README.

## Network

### The charts

The tab charts the last minute of a call:

- what the camera sent, against its cap and its slice of the link;
- while a screen is shared and for a minute after, the same for the share;
- everything sent together against the link's whole estimate (video only;
  audio is not counted).

The lines are a five-second average. The estimate is divided between the
microphone, the screen share and the camera, in that order, and each video
stream follows its slice, so the last chart is where it shows whether
everything together fit.

### The connection report

The *Connection report* switch under the charts is on by default. With it on,
your presence tells the room how your connection is doing and what you get
from each person, and you see what they say. Turning it off stops telling the
room about your connection and hides everyone else's.

Each video's name label then carries signal bars:

| Bars | Meaning |
|---|---|
| three green | good |
| two amber | held by the link: it cannot carry everything being sent |
| one red | poor |
| three hollow grey | not known yet |

A person not reporting has none, and neither does a shared screen; the
person's menu says it in a line. The thresholds are first guesses.

Whatever the switches, your presence says where your media goes (the relay or
a host) and which hosts you hold a connection to, by their ids, never a
hosted room's door.

### People

Under the switch, while the connection report is on and someone else is in
the call, *People* lists everyone, you first, with what each says about their
own connection:

- the link's estimate, round trip and recent loss;
- the frame rate they send;
- whether their camera and share are at their caps or held by the link;
- on iroh, whether the path is direct or relayed.

A person whose build does not report, or who turned it off, is listed as not
reporting. Everyone else also gets a chart of the last 2 minutes built from
their reports, one point every 2 seconds.

### Who gets what

Then a grid: rows send, columns receive, and each cell is what that column's
person gets from that row's (frames a second, and how much later than its
best the video arrives), coloured by quality. The diagonal is each person's
own connection.

A row mostly poor is marked "their upload?", a column mostly poor "their
download?"; a single bad cell stays a single cell.

## Topology

### The map

A map of the room: relays as squares, people as circles (a blue ring on
anyone who could host), and a line for every link.

| Line | Meaning |
|---|---|
| white | carries media; white dashes moving along it show which way, two rows going opposite ways when it carries both |
| grey | a link held with nothing on it |
| dashed | only assumed |
| faint and dashed, to a relay | a relay nobody reaches |

The directions come from what each person's app says about how everyone
else's media reaches it, asked for only while the tab is open.

Click someone to dim everything off their paths and read where their media
goes and comes from, including where what they say and what others see
disagree.

Everyone sits on one ring, you at the top and the relays together at the
bottom, so a line between two people never passes through a relay; a line
that would brush a node it does not end at is drawn curved around it. A
direct call is one white line between the two of you.

The *Animate* switch under it stops the dashes; in a very large room only
your own paths, or the selected person's, move.

### Recovery and rerouting

Under the map, *Recovery and rerouting* holds what a room does without its
relay.

- **Host rooms I'm in** (off by default). While you are in a room, its
  members can also connect through your computer, and their apps remember
  how, so the room can still meet if its relay is down; their video may then
  use your upload.
- **Mark hosts on their videos** (off by default) is a debugging aid.
  Everyone who could host the room has a faint blue border around their
  video, and a host carrying the call for you, because your video goes
  through them or someone's reaches you through them, a bright, thicker one.
  Your own video has the bright border while you pass other people's video
  on. It follows the routes announced as best, which the video follows within
  a moment; the log says those routes in full.
- **Move the call** (off by default) is a test instrument for rooms with
  hosts. With it on, a host's menu offers "Move the call here", and everyone
  else who has the switch on follows the move, sending their video through
  that host's computer until someone chooses "Move the call back to the
  relay", in that host's menu or under that switch (a host still carries the
  call while the relay is unreachable). People who cannot reach the host stay
  on the relay, and the host carries them across.

### Backup relays

Under those, *Backup relays* lists the other relays the room you are in can
meet on while its own relay is down, each with its own token. Outside a room
on a relay it says why there is nothing to list.

- Each row shows the backup's tag (`relay:` and eight characters), its host
  and scheme, where it came from, and how your session to it is doing:
  *Connecting*, *Connected*, *Carrying your video*, *Unreachable, trying
  again* or *Turned away: its token was refused*. Never its link or token. A
  backup is forgotten after a month unheard, and your session to it coming up
  counts as hearing it; in its last week the row says when.
- **Add**: paste a relay link for this room, with its token, and press Add or
  Enter. The call dials it at once. A link for a relay already listed replaces
  its token. The field is emptied once the link is taken, when the window
  closes and when the room changes, and a refusal says why without quoting
  what was pasted: the room's own relay, one already listed, a fifth (a room
  keeps four), or a link that is not a relay's.
- **Remove** hangs up its session at once (your video moves first if it went
  that way) and remembers the relay as removed, so the room announcing it
  again does not bring it back; pasting it again does. The backup carrying
  the call while the relay is unreachable cannot be removed until the relay
  is back.
- **Copy invite** copies the room's link with its hosts and every backup and
  its token in it, as the recent rooms list does. It is for people who should
  join, never for a screen or a log.

A backup only some members can reach splits the room when the relay is down,
unless someone hosts.

While the room's relay carries your video, the app also offers it, unused,
through the next way in: a backup you chose (from your invite link, or added
here), or else a host. Nobody pulls that standby copy while the relay works;
when the relay stops, everyone switches to it at once instead of your video
leaving their screens for a moment. It uses no upload until it is needed. A
backup you only know because someone in the room announced it never holds
it. A relay that freezes without closing still freezes the call until it is
left as silent.

**Use backup relays the room announces** (on by default). Everyone in the room
tells the others, in their presence, the backup relays that work for them,
with the full link and its token, so that someone who joined with an older
link, or was never handed a backup, can use them during the call: the app
keeps such a backup with the room and dials it at once, shown as *Announced
by* someone. Everyone in the room, and every relay that carries the room's
presence, can read those links and tokens.

- **Anyone in the room can announce any relay, and with this switch on you
  connect to it: that relay then sees your address and the room's presence,
  and carries your video if the call fails over to it.** It never holds the
  standby copy of your video that a backup you chose, or a host, holds
  while the room's relay works (above). Adding it here yourself makes it a
  backup you chose. The app accepts this so that a room can move
  to a backup without everyone holding a fresh invite.
- An announced backup only fills a free place: it never replaces one the room
  already uses, and one added from a link outranks announced ones when the
  room keeps four. Of two tokens announced for one relay, the one that runs
  out later is kept.
- A backup you removed stays removed, whoever announces it. Removing it here
  does not remove it for anyone else: to take a backup away from the whole
  room, its relay has to stop accepting its token.
- Off, the call lets go of announced backups at once, keeps no new one,
  announces none it learned from others, and leaves them out of the invites
  you copy; the list then shows only backups from a link, with a line saying
  how many announced ones the room still keeps for when you turn it back on.
  Turned on during a call, it takes in at once what was announced meanwhile.

## Experimental

A switch per feature still being tried out; they may change or go away.
Today:

- *Transcribe calls*.
- *Let programs read the transcript*, described in
  [tool-socket.md](tool-socket.md).

## About

Shows the version and where the log is, which is what to send after a call
that went wrong.
