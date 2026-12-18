//! The path frames take once they leave the local preview.
//!
//! A sibling of `camera`, never chained to it: capture publishes into a
//! [`FrameTap`] and everything here reads from that, so neither side can
//! starve the other. The direction of travel is
//!
//! ```text
//!                        |-> FrameSlot -> VideoPaintSource -> local preview
//! cameras::pump --frame--|
//!                        |-> FrameTap -> encoder -> moq -> a peer
//! ```
//!
//! and the right-hand branch has two implementations that differ only in the
//! middle: [`call`] carries the packets over QUIC to another process, and
//! [`loopback`] hands them straight back to a decoder in this one. Both end in
//! a [`FrameSlot`] -- one per participant on a call, one for the round trip in
//! loopback -- which is why the renderer needs to know nothing about either.

mod adapt;
pub(crate) mod arrival;
mod audio;
pub(crate) mod backup;
mod call;
mod codec_check;
mod follow;
mod forwarded;
pub(crate) mod iroh_stub;
mod fresh;
mod grace;
pub(crate) mod health;
pub(crate) mod door;
mod metrics;
mod loopback;
pub(crate) mod moves;
pub(crate) mod quality;
mod quiet;
mod report;
// Compiled out, not deleted: every test there pins how moq-net 0.3 routed
// one broadcast over several sessions (hop chains, warm and cold cost,
// dynamic offers), none of which 0.22 has. Its replacement pins 0.22's
// identities and claims instead; until then this is the record of what the
// design leaned on.
#[cfg(any())]
mod routes;
pub(crate) mod runtime;
mod share;
mod stamps;
mod status;
pub(crate) mod web;

use std::sync::Arc;

use dioxus_native::prelude::*;

pub use metrics::{Ask, Metrics, Path, PeerStats};
pub use share::{ShareOption, ShareQuality, ShareSource, ShareWish, available as share_available, lists as share_lists, offers_switch as share_offers_switch, sources as share_sources};
pub use status::RemoteStatus;
pub(crate) use call::redacted;
pub(crate) use call::roster;
use call::HostNews;

use crate::args::{Args, Peering};
use crate::audio::Controls;
use crate::camera::{frame_tap, FrameSlot, FrameTap};
use crate::channel::use_channel;
use crate::recent::RecentRooms;

use std::cell::RefCell;
use std::rc::Rc;

/// How long a room has to hold, with no drop, before it is remembered: long
/// enough to outlast a relay turning the session away, short enough that a
/// quick visit still counts.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(3);

/// Somebody whose video we are showing, and the name that keys their tile.
///
/// The id is their iroh endpoint id, read off the path they publish under. It
/// is what `ParticipantVideo` has asked callers for since it was written: a key
/// that survives the list reordering, so two people's video cannot swap tiles.
#[derive(Clone)]
pub struct Participant {
    /// Their endpoint id.
    pub id: String,
    /// Their decoded frames.
    pub slot: FrameSlot,
    /// What their tile says about them: frame rate, and whether they talk.
    /// A screen carries its sharer's entry, so its tile reads their room.
    pub stats: Arc<PeerStats>,
    /// Which of their sources this is: their camera, or a screen they share.
    pub feed: Feed,
    /// Which arrival of this source this is, unique for the run. Part of the
    /// tile's key: a tile's video widget is built once, from the first slot it
    /// is given, so the same source arriving again with a new slot needs a new
    /// tile, or it would paint the old slot's last frame forever.
    pub generation: u64,
}

/// One of a person's sources. Someone sharing a screen is one person with two
/// entries, told apart by this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    Camera,
    Screen,
}

impl Participant {
    /// Enough of the id to tell two people apart in a log or a label, without
    /// carrying 64 hex characters around.
    pub fn short(&self) -> String {
        crate::name::short(&self.id)
    }
}

/// What the call thread tells the interface about who is here.
///
/// Membership crosses as messages rather than as shared state because it is
/// discovered on a worker thread and signals are `!Send` -- the same reason
/// status does.
pub(super) enum ParticipantEvent {
    /// Somebody is publishing; here is where their frames will arrive.
    Joined {
        id: String,
        slot: FrameSlot,
        stats: Arc<PeerStats>,
        feed: Feed,
    },
    /// They stopped publishing that source.
    Left { id: String, feed: Feed },
    /// The call is over; everyone goes.
    Cleared,
}

/// The call, as the interface sees it: who is here and what it is doing.
#[derive(Clone)]
pub struct Remote {
    /// Hand this to `use_camera_stream` so captured frames reach the encoder.
    pub tap: FrameTap,
    /// Everyone else on the call, in the order they arrived.
    ///
    /// In `--loopback` this holds exactly one entry, our own round-tripped
    /// video, so the interface has one way to render a tile rather than two.
    pub participants: Signal<Vec<Participant>>,
    /// What the connection is doing, for the UI to show.
    pub status: Signal<RemoteStatus>,
    /// Our own endpoint id once bound, for the UI to show and copy.
    ///
    /// `None` until the endpoint is up, and forever in `--loopback`, which
    /// binds nothing.
    pub me: Signal<Option<String>>,
    /// Chooses who to talk to.
    ///
    pub connect: Callback<Peering>,
    /// Takes back a choice that has not become a call yet, returning to idle.
    ///
    /// Only meaningful while [`RemoteStatus::is_cancellable`] -- once a peer is
    /// connected, stopping is a hang-up, which the peer has to be told about;
    /// that goes through Leave instead.
    pub cancel: Callback<()>,
    /// Live numbers for the call: rtt, loss, bitrate, incoming frame rate.
    pub metrics: Arc<Metrics>,
    /// The microphone, and whether the peer is talking.
    ///
    /// Shared rather than messaged: the publication's controls are `Send +
    /// Sync` and only set a flag the capture driver reads, so this thread can
    /// call them directly. It outlives any one call -- muting while idle stays
    /// true when the next call starts.
    pub audio: Arc<Controls>,
    /// Ourselves, as our own tile shows us and as the room is told: whether
    /// our camera and microphone are on. The controls write it; the call
    /// announces it in our presence document.
    pub local: Arc<PeerStats>,
    /// What we want to share. The bar writes it; each call attempt serves it.
    pub share: ShareWish,
    /// Rooms joined before, for the idle screen to offer again. Recorded here,
    /// on arriving in the room, and changed by the list's own buttons.
    pub recent: Signal<RecentRooms>,
    /// Transcribing what is said: on and off, and lines and status for
    /// whoever listens. Off unless `--transcribe` says otherwise.
    pub transcriber: Arc<crate::transcribe::worker::Transcriber>,
    /// Each join's transcript file: which one is being written, for the
    /// transcript panel to point at.
    pub transcripts: Arc<crate::transcribe::file::Transcripts>,
    /// The Experimental tab's switch for it, which turns it on and off.
    pub transcription: Arc<crate::transcribe::switch::Transcription>,
    /// The tool socket: programs following the transcript and posting back.
    pub tools: Arc<crate::tools::server::Tools>,
    /// The room's backup relays, as the Topology tab lists and changes them.
    pub(crate) backups: Backups,
}

/// What the Topology tab holds of the backup relays of the room we are in.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Backups {
    /// The identity of the room this join is in (`recent::identity`), from
    /// the decision to join until the attempt ends; `None` outside a join
    /// on a relay.
    pub(crate) room: Signal<Option<String>>,
    /// The backup relays this join uses, as last handed to it. Each holds
    /// its token: shown only through `Backup::shown` and its tag.
    pub(crate) listed: Signal<Vec<backup::Backup>>,
    /// Adds or removes one, for the room in `room`, and hands the join the
    /// new set at once.
    pub(crate) edit: Callback<BackupEdit, Result<BackupDone, backup::Refused>>,
    /// Turns the use of backups others announce on or off: saved, and the
    /// running join handed the new set at once.
    pub(crate) announced: Callback<bool>,
}

/// A change to the room's backup relays, asked for on the Topology tab.
/// Carries a link and its token: no `Debug`.
pub(crate) enum BackupEdit {
    /// A link as pasted.
    Add(String),
    /// A backup by its tag.
    Remove(String),
}

/// What was done: which backup, and whether a link for it was replaced.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BackupDone {
    pub(crate) tag: String,
    pub(crate) replaced: bool,
}

/// The backup relays a join on the room `key` uses, worked out afresh and
/// handed to it through `doors`; returned for the Topology tab's list.
///
/// **The one way the set changes**, here or anywhere: the invite's backups
/// still waiting to be kept (`waiting`), then those the room keeps, each
/// relay once, and only those [`backup::usable`] while the switch for
/// announced ones is `announced_on`. Whatever adds to a room's backups (the
/// tab, an invite, the room's presence) changes `rooms.json` or `waiting`
/// and then calls this, so the switch and the removals are honoured in one
/// place and the call never decides what to dial.
pub(crate) fn refresh_backups(
    key: &str,
    recent: &RecentRooms,
    waiting: &[(String, backup::Backup)],
    doors: &door::Doors,
    announced_on: bool,
) -> Vec<backup::Backup> {
    let invited = waiting.iter().filter(|(room, _)| room == key).map(|(_, backup)| backup);
    let kept = recent.backups_for(key, crate::recent::now());
    let used = backup::in_use(invited, &kept, announced_on);
    doors.set_backups(key.to_string(), backup::Handed::of(&used));
    used
}

/// Takes in a backup announced for a room, by its key.
type TakeAnnounced = dyn Fn(&str, backup::Backup);

/// Starts whichever remote path the command line asked for.
///
/// One hook and one tile for both, because the difference is a matter of where
/// the packets went, and every stage on either side of that is shared. The
/// loopback is not a mock: it runs the same encoder, the same decoder and the
/// same drain, so what it proves carries over.
///
/// Runs once, and the call thread it starts outlives any one call: an ending
/// puts the controls back rather than closing the app down. Hanging up on a
/// live peer and calling a second one still need decisions nothing here makes.
pub fn use_remote() -> Remote {
    let mut status = use_signal(|| RemoteStatus::Binding);
    let mut me = use_signal(|| Option::<String>::None);
    let mut participants = use_signal(Vec::<Participant>::new);
    let mut recent = use_signal(RecentRooms::load);
    // The room last asked for, until it is reached. Kept on this side so the
    // token never travels in a status, which is shown and compared.
    let mut chosen = use_signal(|| Option::<url::Url>::None);
    // **Remembered once the room has held, not when it is first reached.** A
    // relay that refuses a token still lets the session report connected for
    // an instant before closing it, over and over as the session redials, so
    // "reached the room" alone would remember a link that never worked. Each
    // arrival starts a short wait on a thread of its own; any status that is
    // not "in the room" in the meantime bumps the count, and the wait's
    // message then finds it stale.
    let mut arrival = use_signal(|| 0u64);
    // The doors issued for rooms joined with hosting on; see `door::Doors`.
    let doors = use_hook(|| Arc::new(door::Doors::default()));
    // Hosts heard, or listed by an invite, for a room not remembered yet,
    // keyed by the room's identity: kept when it is, dropped if it never is.
    // Not a signal, because nothing on screen reads it.
    let waiting: Rc<RefCell<Vec<(String, crate::recent::Host)>>> = use_hook(|| Rc::new(RefCell::new(Vec::new())));
    // The same for the backup relays an invite lists: kept with the room
    // once it is remembered, and dialled by the join meanwhile.
    let waiting_backups: Rc<RefCell<Vec<(String, backup::Backup)>>> = use_hook(|| Rc::new(RefCell::new(Vec::new())));
    // Ourselves, as our own tile shows us and as the room is told. Made
    // here rather than with the rest, so the backups' refresh below can read
    // its switch.
    let local = use_hook(|| Arc::new(PeerStats::default()));
    // Every backup announced to this join, in memory only and only until
    // the next decision, whatever the switch says: what turning the switch
    // on during the call takes in at once, since the call passes each link
    // on once a join. Nothing here is kept in `rooms.json` or dialled while
    // the switch is off.
    let announced: Rc<RefCell<Vec<(String, backup::Backup)>>> = use_hook(|| Rc::new(RefCell::new(Vec::new())));
    let mut room = use_signal(|| Option::<String>::None);
    let listed = use_signal(Vec::<backup::Backup>::new);
    // Hands the join the backups it should hold now, and lists them, for
    // the room it is in. Every change to a room's backups ends here.
    let refresh: Rc<dyn Fn(&str)> = Rc::new({
        let doors = doors.clone();
        let waiting_backups = waiting_backups.clone();
        let local = local.clone();
        move |key: &str| {
            let used = refresh_backups(key, &recent.peek(), &waiting_backups.borrow(), &doors, local.announced_backups());
            let mut listed = listed;
            if room.peek().as_deref() == Some(key) && *listed.peek() != used {
                listed.set(used);
            }
        }
    });
    // Takes in a backup someone announced for the room `key`, by the rules
    // in `backup`: only with the switch on, only into a free place, and
    // never one removed here; kept with the room, or with what waits to be
    // kept, then handed to the join.
    let take_announced: Rc<TakeAnnounced> = Rc::new({
        let waiting_backups = waiting_backups.clone();
        let refresh = refresh.clone();
        let local = local.clone();
        move |key: &str, heard: backup::Backup| {
            if !backup::usable(heard.told_by(), local.announced_backups()) {
                return;
            }
            let now = crate::recent::now();
            let tag = heard.tag();
            let by = heard.told_by().map(crate::name::short).unwrap_or_default();
            // Removed here: it stays removed, whoever announces it.
            if recent.peek().dropped_backup(key, &heard.identity()) {
                return;
            }
            let used = {
                let waiting = waiting_backups.borrow();
                let invited = waiting.iter().filter(|(room, _)| room == key).map(|(_, backup)| backup);
                backup::in_use(invited, &recent.peek().backups_for(key, now), true)
            };
            let named = heard.identity();
            let new = !used.iter().any(|backup| backup.identity() == named);
            if !backup::takes(&used, &heard) {
                tracing::info!("not using {} announced by {by}: this room has {} backup relays already", backup::spoken(&tag), backup::BACKUPS_KEPT);
                return;
            }
            let known = recent.peek().rooms().iter().any(|entry| entry.key() == key);
            if known {
                let mut recent = recent;
                crate::recent::change(&mut recent, |list| {
                    list.heard_backup(key, heard, now);
                });
            } else {
                let mut waiting = waiting_backups.borrow_mut();
                let (ours, rest): (Vec<_>, Vec<_>) = waiting.drain(..).partition(|(room, _)| room == key);
                let mut ours: Vec<backup::Backup> = ours.into_iter().map(|(_, backup)| backup).collect();
                backup::heard(&mut ours, &mut backup::Dropped::new(), heard, now);
                *waiting = rest;
                waiting.extend(ours.into_iter().map(|backup| (key.to_string(), backup)));
            }
            // A link for one already used is kept only if its token outlasts
            // ours (`backup::heard`), which is not worth a line of its own.
            if new {
                tracing::info!("using {} announced by {by}", backup::spoken(&tag));
            }
            refresh(key);
        }
    });
    let settled = use_channel({
        let refresh = refresh.clone();
        let doors = doors.clone();
        let waiting = waiting.clone();
        let waiting_backups = waiting_backups.clone();
        move |waited_for: u64| {
            if *arrival.peek() != waited_for {
                return;
            }
            let pending = chosen.peek().clone();
            if let Some(url) = pending {
                // Cleared, so a reconnect later in the call does not record it
                // again.
                chosen.set(None);
                tracing::info!("remembering {}", redacted(&url));
                let key = crate::recent::identity(&url);
                let now = crate::recent::now();
                let door = doors.get(&key);
                let hosts: Vec<crate::recent::Host> = {
                    let mut waiting = waiting.borrow_mut();
                    let (ours, rest) = waiting.drain(..).partition(|(room, _)| *room == key);
                    *waiting = rest;
                    ours.into_iter().map(|(_, host)| host).collect()
                };
                let backups: Vec<backup::Backup> = {
                    let mut waiting = waiting_backups.borrow_mut();
                    let (ours, rest) = waiting.drain(..).partition(|(room, _)| *room == key);
                    *waiting = rest;
                    ours.into_iter().map(|(_, backup)| backup).collect()
                };
                if !backups.is_empty() {
                    tracing::info!("keeping {} backup relays with this room", backups.len());
                }
                crate::recent::change(&mut recent, |list| {
                    list.joined(&url, now);
                    if let Some(door) = door {
                        list.keep_door(&key, &door);
                    }
                    for host in hosts {
                        list.heard(&key, host, now);
                    }
                    for backup in backups {
                        list.heard_backup(&key, backup, now);
                    }
                });
                // Moved from waiting to kept: the same set, unless keeping
                // them pushed one out past the cap.
                refresh(&key);
            }
        }
    });
    // What the call hears about the room's hosts. Written to the list only
    // when the room is in it; the call sends only changes, so this is rare.
    let heard = use_channel({
        let waiting = waiting.clone();
        let refresh = refresh.clone();
        let announced = announced.clone();
        let take_announced = take_announced.clone();
        move |news: HostNews| match news {
            HostNews::Heard { room, id, door, told_by } => {
                let now = crate::recent::now();
                let Some(host) = crate::recent::Host::new(&id, &door, Some(&told_by), now) else { return };
                let known = recent.peek().rooms().iter().any(|entry| entry.key() == room);
                if known {
                    crate::recent::change(&mut recent, |list| {
                        list.heard(&room, host, now);
                    });
                } else {
                    waiting.borrow_mut().push((room, host));
                }
            }
            HostNews::Stopped { room, id } => {
                waiting.borrow_mut().retain(|(waiting_room, host)| !(*waiting_room == room && host.id() == id));
                let known = recent.peek().rooms().iter().any(|entry| entry.key() == room);
                if known {
                    crate::recent::change(&mut recent, |list| list.forget(&room, &id));
                }
            }
            // At most hourly per backup (`backup::REFRESHED_AFTER`), so a
            // session that flaps does not rewrite the file each time.
            HostNews::BackupUp { room, tag } => {
                let now = crate::recent::now();
                if recent.peek().backup_due(&room, &tag, now) {
                    crate::recent::change(&mut recent, |list| {
                        list.backup_reached(&room, &tag, now);
                    });
                    refresh(&room);
                }
            }
            // Remembered for the switch whatever it says, then taken in
            // if it says so.
            HostNews::Backup { room, link, told_by } => {
                let Ok(main) = url::Url::parse(&room) else { return };
                let now = crate::recent::now();
                let Some(heard) = backup::Backup::new(&link, &main, Some(&told_by), now) else { return };
                {
                    let mut announced = announced.borrow_mut();
                    let (ours, rest): (Vec<_>, Vec<_>) = announced.drain(..).partition(|(key, _)| *key == room);
                    let mut ours: Vec<backup::Backup> = ours.into_iter().map(|(_, backup)| backup).collect();
                    backup::heard(&mut ours, &mut backup::Dropped::new(), heard.clone(), now);
                    *announced = rest;
                    announced.extend(ours.into_iter().map(|backup| (room.clone(), backup)));
                }
                take_announced(&room, heard);
            }
        }
    });
    let mut arrivals = 0u64;
    let joined = use_channel(move |event: ParticipantEvent| match event {
        ParticipantEvent::Joined { id, slot, stats, feed } => {
            arrivals += 1;
            let mut list = participants.write();
            // A second announce of the same source replaces the first: two
            // entries would be two tiles under one key.
            list.retain(|p| !(p.id == id && p.feed == feed));
            list.push(Participant {
                id,
                slot,
                stats,
                feed,
                generation: arrivals,
            })
        }
        ParticipantEvent::Left { id, feed } => {
            participants.write().retain(|p| !(p.id == id && p.feed == feed))
        }
        ParticipantEvent::Cleared => participants.write().clear(),
    });
    // Status crosses from the call thread, which cannot touch a signal.
    let updates = use_channel(move |next: RemoteStatus| {
        // Here, at the status's source, rather than from what the page
        // renders: the updater's worker must not restart the app under a call.
        crate::update::set_call_active(next.is_cancellable());
        // The key arrives inside a status rather than on its own channel: the
        // call thread already reports it that way, and a second channel would
        // be a second thing to keep in step.
        if let RemoteStatus::Idle { me: bound } = &next {
            me.set(Some(bound.clone()));
        }
        // The attempt is over: its room's backups are nothing to change now.
        if matches!(next, RemoteStatus::Ended | RemoteStatus::Failed { .. }) && room.peek().is_some() {
            room.set(None);
        }
        // The label check drops a late arrival from a room already cancelled
        // in favour of another.
        let count = *arrival.peek() + 1;
        arrival.set(count);
        if let RemoteStatus::InRoom { room, .. } = &next {
            let pending = chosen.peek().clone();
            if pending.is_some_and(|url| call::room_label(&url) == *room) {
                let settled = settled.clone();
                let spawned = std::thread::Builder::new().name("room-settled".into()).spawn(move || {
                    std::thread::sleep(SETTLED);
                    let _ = settled.unbounded_send(count);
                });
                if let Err(error) = spawned {
                    tracing::warn!("could not start the wait that remembers a room: {error}");
                }
            }
        }
        status.set(next);
    });

    use_hook(|| {
        let audio = Arc::new(Controls::default());
        // The out-of-room volume, as last set. Read once here; the subroom
        // menu saves it as it changes.
        let saved = crate::settings::Settings::load();
        if let Some(volume) = saved.crosstalk_volume {
            audio.set_crosstalk_volume(volume);
        }
        if let Some(muted) = saved.crosstalk_muted {
            audio.set_crosstalk_muted(muted);
        }
        // Each person's volume, the same way: a tile's menu saves it.
        for (who, voice) in &saved.peer_volumes {
            audio.set_peer_volume(who, voice.percent as f32 / 100.0);
        }
        // Whether muting keeps the microphone open; the Profile tab changes
        // it from here on, and the flag turns it on for a run, unsaved.
        audio.set_keep_open(saved.keeps_mic_open() || crate::args::Args::get().keep_mic_open);
        let metrics = Arc::new(Metrics::default());
        let local = local.clone();
        // Our name, as last saved or as this run was told; the Profile tab
        // changes it from here on.
        let name = crate::args::Args::get().name.as_deref().or(saved.name.as_deref());
        local.set_name(name.and_then(crate::name::clean));
        // Whether we report our connection and show others'; the Network
        // tab changes it from here on, and the call reads it as it goes.
        local.set_connection_report(saved.connection_report_on());
        // Whether we host the rooms we join: read by each join as it starts,
        // and by a join that started with it on for as long as it lasts.
        // Not while this build cannot accept members (`iroh_stub::hosting`),
        // which says so once here.
        let hosting = saved.hosts_rooms() || crate::args::Args::get().host_rooms;
        if hosting && !iroh_stub::hosting(hosting) {
            tracing::info!("not hosting rooms: {}", iroh_stub::UNSUPPORTED);
        }
        local.set_host_rooms(iroh_stub::hosting(hosting));
        // Whether we follow moves of the call; the Topology tab changes it.
        local.set_move_calls(saved.moves_calls() || crate::args::Args::get().move_calls);
        // Whether tiles show the way each video arrives; the Topology tab
        // changes it from here on.
        local.set_show_routes(saved.shows_routes() || crate::args::Args::get().show_routes);
        // Whether backups others announce are used; the flag wins either way
        // for its run. Read only on this side (`backup::usable`).
        local.set_announced_backups(crate::args::Args::get().announced_backups.unwrap_or(saved.uses_announced_backups()));
        // The camera and microphone as launched. Our entry starts "on" for
        // both, and only a click changes it, so without this a camera started
        // off was announced as on, and so was a microphone that `--no-audio`
        // never opened: the room waited on a frame or a voice that never came.
        local.set_camera(!crate::args::Args::get().camera_off);
        if crate::args::Args::get().no_audio {
            local.set_mic(false);
        }
        // What every decision to join goes through: the hosts an invite
        // lists come off the link before it goes anywhere, and with hosting
        // on the room gets its door, the one it already has or a new one.
        let prepare = {
            let doors = doors.clone();
            let waiting = waiting.clone();
            let waiting_backups = waiting_backups.clone();
            let announced = announced.clone();
            let local = local.clone();
            let refresh = refresh.clone();
            move |peering: Peering| -> Peering {
                let mut room = room;
                // A new decision: what was announced to the last join is
                // no news for this one.
                announced.borrow_mut().clear();
                let Peering::Join(url) = peering else {
                    room.set(None);
                    return peering;
                };
                let crate::recent::Invite {
                    link: url,
                    hosts: invited,
                    backups,
                } = crate::recent::split_invite(&url, crate::recent::now());
                let key = crate::recent::identity(&url);
                // Where else the room can meet, for the join to dial beside the
                // relay: what the room has heard, then what the invite lists,
                // each host once.
                let mut hosts: Vec<door::Known> = Vec::new();
                for host in recent.peek().hosts_for(&key, crate::recent::now()).iter().chain(&invited) {
                    if !hosts.iter().any(|known| known.id == host.id()) {
                        hosts.push(door::Known {
                            id: host.id().to_string(),
                            door: host.door().to_string(),
                        });
                    }
                }
                doors.set_hosts(key.clone(), hosts);
                {
                    let mut waiting = waiting.borrow_mut();
                    // A new decision: what an earlier attempt left is stale.
                    waiting.clear();
                    waiting.extend(invited.into_iter().map(|host| (key.clone(), host)));
                    let mut waiting_backups = waiting_backups.borrow_mut();
                    waiting_backups.clear();
                    waiting_backups.extend(backups.into_iter().map(|backup| (key.clone(), backup)));
                }
                // Its backup relays: what the invite lists, then what the
                // room has kept, each relay once. An invite's link for a
                // relay is the newest heard, so it wins.
                if room.peek().as_deref() != Some(key.as_str()) {
                    room.set(Some(key.clone()));
                }
                refresh(&key);
                if local.host_rooms() {
                    let door = recent.peek().door_for(&key).map(Ok).unwrap_or_else(door::fresh);
                    match door {
                        Ok(door) => doors.issue(key, door),
                        Err(error) => tracing::warn!("not hosting this room: {error}"),
                    }
                } else {
                    // Only a room joined with hosting on is given a door.
                    doors.withdraw(&key);
                }
                Peering::Join(url)
            }
        };
        let transcriber = Arc::new(crate::transcribe::worker::Transcriber::new(audio.transcript_feed(), local.clone()));
        transcriber.set_floor(saved.transcribe_floor());
        if let Some(value) = &Args::get().transcribe {
            transcriber.start_from_flag(value);
        }
        let transcripts = Arc::new(crate::transcribe::file::Transcripts::in_data_folder());
        transcripts.follow(&transcriber);
        // The switch as saved; the flag, given, holds until it is touched.
        let transcription = crate::transcribe::switch::Transcription::start(
            transcriber.clone(),
            saved.transcribes(),
            saved.transcribe_model(),
            Args::get().transcribe.is_some(),
        );
        // The tool socket, as saved or as `--tools` says; served only while
        // transcription runs.
        let tools = crate::tools::server::Tools::start(
            transcriber.clone(),
            transcripts.clone(),
            saved.serves_tools() || Args::get().tools,
        );
        let share = ShareWish::new();
        let (tap, feed) = frame_tap();
        // The decision, not the feed, is what gets deferred. The call thread
        // takes the feed at startup and parks on this receiver after binding,
        // so there is no window where two pipelines could own one feed --
        // `frame_tap` has a single slot and would let them steal from each
        // other.
        //
        // A stream rather than a one-shot: a choice can be taken back while it
        // is still only a choice (`Peering::Idle` means "cancel"). Once a peer
        // is connected the UI stops offering it -- stopping then is a hang-up,
        // which the peer has to be told about, so it goes through Leave.
        let (decide, decided) = futures_channel::mpsc::unbounded::<Peering>();

        match Args::get().peering.clone() {
            Peering::Loopback => {
                status.set(RemoteStatus::Loopback);
                let slot = FrameSlot::default();
                let stats = Arc::new(PeerStats::default());
                loopback::spawn(feed, slot.clone(), stats.clone(), audio.clone());
                // A participant like any other, so the tile below is rendered by
                // the same code a real peer's is.
                participants.set(vec![Participant {
                    id: "loopback".to_string(),
                    slot,
                    stats,
                    feed: Feed::Camera,
                    generation: 0,
                }]);
            }
            peering => {
                call::spawn(
                    decided,
                    feed,
                    updates,
                    joined,
                    audio.clone(),
                    metrics.clone(),
                    local.clone(),
                    share.clone(),
                    doors.clone(),
                    heard,
                    transcripts.clone(),
                );
                // `--listen` / `--dial` decide immediately; `Idle` waits for the
                // UI. The CLI path is deliberately unchanged: it is how two
                // instances get driven from a script.
                if peering != Peering::Idle {
                    crate::update::set_call_active(true);
                    let peering = prepare.clone()(peering);
                    if let Peering::Join(url) = &peering {
                        chosen.set(Some(url.clone()));
                    }
                    let _ = decide.unbounded_send(peering);
                }
            }
        }

        let connect = Callback::new({
            let decide = decide.clone();
            move |peering: Peering| {
                let peering = prepare(peering);
                // At once, before the call's first status arrives: an update
                // must not restart the app in that gap.
                if peering != Peering::Idle {
                    crate::update::set_call_active(true);
                }
                chosen.set(match &peering {
                    Peering::Join(url) => Some(url.clone()),
                    _ => None,
                });
                // Failure means the call thread is gone, which the status line
                // will already be saying.
                let _ = decide.unbounded_send(peering);
            }
        });
        // Takes back a choice that has not become a call yet. Same channel, so
        // the call thread sees the two in the order they were pressed.
        let cancel = Callback::new(move |()| {
            chosen.set(None);
            room.set(None);
            let _ = decide.unbounded_send(Peering::Idle);
        });
        // The Topology tab's add and remove: `rooms.json` (or, for a room
        // not remembered yet, what waits to be kept with it), then the join.
        let edit = Callback::new({
            let waiting_backups = waiting_backups.clone();
            let local = local.clone();
            let refresh = refresh.clone();
            move |edit: BackupEdit| -> Result<BackupDone, backup::Refused> {
                let Some(key) = room.peek().clone() else { return Err(backup::Refused::NoRoom) };
                let known = recent.peek().rooms().iter().any(|entry| entry.key() == key);
                let now = crate::recent::now();
                let done = match edit {
                    BackupEdit::Add(link) => {
                        let link = link.trim();
                        // Against what the join uses, which for a room not
                        // remembered yet is what waits to be kept.
                        let used = listed.peek().clone();
                        if let Some(refusal) = backup::refused(link, &key, &used) {
                            return Err(refusal);
                        }
                        let tag = if known {
                            let mut added = Err(backup::Refused::NoRoom);
                            crate::recent::change(&mut recent, |list| added = list.add_backup(&key, link, now));
                            added?.0
                        } else {
                            let main = url::Url::parse(&key).map_err(|_| backup::Refused::NoRoom)?;
                            let backup = backup::Backup::new(link, &main, None, now).ok_or(backup::Refused::StrayParts)?;
                            backup.tag()
                        };
                        // The invite's link for this relay would win over the
                        // one just pasted: the pasted one is newer.
                        {
                            let mut waiting = waiting_backups.borrow_mut();
                            waiting.retain(|(room, backup)| !(*room == key && backup.tag() == tag));
                            if !known {
                                if let Ok(main) = url::Url::parse(&key) {
                                    waiting.extend(backup::Backup::new(link, &main, None, now).map(|backup| (key.clone(), backup)));
                                }
                            }
                        }
                        let replaced = used.iter().any(|backup| backup.tag() == tag);
                        if replaced {
                            tracing::info!("a new link for {} of this room", backup::spoken(&tag));
                        } else {
                            tracing::info!("added {} to this room", backup::spoken(&tag));
                        }
                        BackupDone { tag, replaced }
                    }
                    BackupEdit::Remove(tag) => {
                        // Our media on it, and the main relay not up: it is
                        // all that carries the call here.
                        let carrying = local.sending() == Some(arrival::Sending::Backup(tag.clone()));
                        if carrying && !local.held().iter().any(|held| held == web::HELD_RELAY) {
                            return Err(backup::Refused::CarriesTheCall);
                        }
                        if known {
                            crate::recent::change(&mut recent, |list| {
                                list.drop_backup(&key, &tag);
                            });
                        }
                        waiting_backups.borrow_mut().retain(|(room, backup)| !(*room == key && backup.tag() == tag));
                        tracing::info!("removed {} from this room", backup::spoken(&tag));
                        BackupDone { tag, replaced: false }
                    }
                };
                refresh(&key);
                Ok(done)
            }
        });

        // The Topology tab's switch for backups others announce: saved, and
        // the running join handed the new set at once. Turned on, what was
        // announced to this join meanwhile is taken in now; turned off, the
        // join lets go of every announced backup and stops passing them on.
        let announced_switch = Callback::new({
            let local = local.clone();
            let refresh = refresh.clone();
            let announced = announced.clone();
            let take_announced = take_announced.clone();
            move |on: bool| {
                local.set_announced_backups(on);
                crate::settings::Settings::update(move |settings| settings.announced_backups = Some(on));
                tracing::info!("backup relays announced by others {}", if on { "used" } else { "not used" });
                let Some(key) = room.peek().clone() else { return };
                if on {
                    let heard: Vec<backup::Backup> =
                        announced.borrow().iter().filter(|(room, _)| *room == key).map(|(_, backup)| backup.clone()).collect();
                    for backup in heard {
                        take_announced(&key, backup);
                    }
                }
                refresh(&key);
            }
        });

        Remote {
            tap,
            participants,
            status,
            me,
            connect,
            cancel,
            audio,
            metrics,
            local,
            share,
            recent,
            transcriber,
            transcripts,
            transcription,
            tools,
            backups: Backups {
                room,
                listed,
                edit,
                announced: announced_switch,
            },
        }
    })
}

/// What the socket tests share for reading the moq stack.
#[cfg(test)]
pub(crate) mod testing {
    /// An announcement's path and whether it is now present; `None` for a
    /// kind added upstream that says neither.
    pub(crate) fn listed(event: &moq_net::announce::Event) -> Option<(&str, bool)> {
        match event {
            moq_net::announce::Event::Present(announce) => Some((announce.prefix.as_str(), true)),
            moq_net::announce::Event::Absent(announce) => Some((announce.prefix.as_str(), false)),
            _ => None,
        }
    }

    /// Whether an announcement says `path` is present (`present`) or absent.
    pub(crate) fn says(event: &moq_net::announce::Event, path: &str, present: bool) -> bool {
        listed(event) == Some((path, present))
    }

    /// The broadcast at `path` once something serves it: the first one a
    /// follow yields, which waits for the path to be announced, where a
    /// plain request gives up once nothing covers it.
    pub(crate) async fn served(origin: &moq_net::origin::Consumer, path: &str) -> Option<moq_net::broadcast::Consumer> {
        origin.follow(path, None).ok()?.available().await.ok().flatten()
    }

    /// An origin that hands each session what it learned from the others,
    /// as a relay's does and as a host's shared one does in the app. A
    /// plain one gives a moq-lite-07 peer only its own claims, so a test
    /// relay made of one would keep its members apart.
    pub(crate) fn relaying() -> moq_net::origin::Producer {
        let mut config = moq_net::origin::Config::default();
        config.proxy = true;
        moq_tokio::origin::spawn_config(config)
    }

    /// Track info for a track stamped in milliseconds, as the tests' frames
    /// are: a track with no info is untimed and refuses a scaled stamp.
    pub(crate) fn millis() -> moq_net::track::Info {
        moq_net::track::Info::default().with_timescale(moq_net::Timescale::MILLI)
    }
}
