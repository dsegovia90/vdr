//! The Topology tab's backup relays: the room's other relays, listed with
//! how each session to them is doing, a field to add one, and a way to hand
//! the room on with them.
//!
//! **A backup's link is a secret, and so is the field's text.** What a row
//! shows is the backup's tag and its host and scheme (`Backup::shown`), never
//! its link. A link pasted into the field holds a token, so the field is
//! emptied when it has been taken, when the window closes and when the room
//! changes; it is kept after a refusal, as the connect row keeps a link it
//! could not join, so it can be corrected. No refusal quotes it.
//!
//! **What is listed is what the join uses** (`net::Backups::listed`), which
//! the interface works out in one place and hands the join at the same time:
//! a change here reaches the running call at once, with no rejoin.
//!
//! **The switch for backups others announce** is a setting, shown wherever
//! the section is. Off, the join lets go of every backup someone announced,
//! passes none on, keeps no new one and leaves them out of the invite we
//! copy. The list shows what the join uses, so they leave it too; a line
//! says how many the room still keeps for when it is turned back on.
//!
//! **How each session is doing is sampled off the page**, once a second
//! while the window is open, and sent only on a change: any message wakes
//! the page, and a woken page repaints the whole window.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dioxus_native::prelude::*;

use super::super::connect::copy_to_clipboard;
use super::super::keys::{KeyFocus, SettingsPanel};
use super::super::{Button, Size};
use super::updates::Switch;
use super::{Heading, Row as SettingRow};
use crate::channel::use_channel;
use crate::net::backup::{self, Reach};
use crate::net::{BackupEdit, Backups, Participant, PeerStats, RemoteStatus};
use crate::recent::RecentRooms;

/// How often the list looks at how each backup's session is doing.
const POLL: Duration = Duration::from_secs(1);

/// How long before a backup is forgotten the list starts saying when.
const WARN_BEFORE: u64 = 7 * 24 * 60 * 60;

/// Where we are, as far as backup relays go.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Situation {
    /// Not in a call: nothing to add a backup to.
    Outside,
    /// A call straight to one person: no relay.
    Direct,
    /// A room that meets on this computer (`--host`): no relay either.
    Hosted,
    /// A room on a relay, joining or in it.
    OnRelay,
}

/// Where we are, from the call's status and the room the join is in. A join
/// on a relay always has a room; one without is a call straight to someone
/// or a room hosted here.
fn situation(status: &RemoteStatus, room: Option<&str>) -> Situation {
    if room.is_some() {
        return Situation::OnRelay;
    }
    match status {
        RemoteStatus::InRoom { .. } | RemoteStatus::Joining { .. } => Situation::Hosted,
        RemoteStatus::Listening { .. } | RemoteStatus::Dialing { .. } | RemoteStatus::Connected { .. } | RemoteStatus::Reconnecting => {
            Situation::Direct
        }
        _ => Situation::Outside,
    }
}

/// What the section says in place of the list where there is no relay.
fn why_none(situation: Situation) -> Option<&'static str> {
    match situation {
        Situation::Outside => Some("Join a room to add backup relays to it."),
        Situation::Direct => Some("A direct call has no relay to back up."),
        Situation::Hosted => Some("This room meets on this computer, not on a relay, so it has no backup relays."),
        Situation::OnRelay => None,
    }
}

/// What a row says about a backup's session, and its classes, whole strings
/// so Tailwind finds them. `carrying` is the backup our media goes through.
fn said(tag: &str, reach: Option<Reach>, carrying: Option<&str>) -> (&'static str, &'static str) {
    if carrying == Some(tag) {
        return ("Carrying your video", "shrink-0 whitespace-nowrap text-xs text-emerald-400");
    }
    match reach {
        Some(Reach::Up) => ("Connected", "shrink-0 whitespace-nowrap text-xs text-neutral-300"),
        Some(Reach::Draining) => ("Going away", "shrink-0 whitespace-nowrap text-xs text-amber-400"),
        Some(Reach::Retrying) => ("Unreachable, trying again", "shrink-0 whitespace-nowrap text-xs text-amber-400"),
        Some(Reach::TurnedAway) => ("Turned away: its token was refused", "shrink-0 whitespace-nowrap text-xs text-red-400"),
        Some(Reach::Dialling) | None => ("Connecting", "shrink-0 whitespace-nowrap text-xs text-neutral-400"),
    }
}

/// Where a backup came from, in words.
///
/// The short id comes first and always: a name is only what they call
/// themselves, and it is known only while they are in the call.
fn origin(told_by: Option<&str>, name: Option<&str>) -> String {
    match (told_by, name) {
        (None, _) => "From a link".to_string(),
        (Some(id), Some(name)) => format!("Announced by {} ({name})", crate::name::short(id)),
        (Some(id), None) => format!("Announced by {}", crate::name::short(id)),
    }
}

/// What the poller samples: each backup's session by tag, the backup our
/// media goes through, and the names of the people here, by id.
type Sample = (BTreeMap<String, Reach>, Option<String>, BTreeMap<String, String>);

/// The people here, for the poller's thread: signals are not `Send`.
#[derive(Clone, Default)]
struct Roster(Arc<Mutex<People>>);

/// Everyone here by id, with where their name is read.
type People = Vec<(String, Arc<PeerStats>)>;

/// One slot for the component's life, so the same slot is the same prop.
impl PartialEq for Roster {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// When a backup last heard at `heard` will be forgotten, said only in its
/// last week: a backup is kept a month unheard, and its session coming up
/// counts as hearing it.
fn forgotten(heard: u64, now: u64) -> Option<String> {
    let at = heard.saturating_add(backup::EXPIRES);
    (at.saturating_sub(now) < WARN_BEFORE).then(|| format!("Forgotten on {} unless heard again", crate::recent::date(at)))
}

/// What the list says while announced backups are switched off and the room
/// keeps `kept` of them: they are not lost, only not used.
fn set_aside(kept: usize) -> Option<String> {
    match kept {
        0 => None,
        1 => Some("1 backup relay announced by others is kept for this room but not used while that is off.".to_string()),
        n => Some(format!("{n} backup relays announced by others are kept for this room but not used while that is off.")),
    }
}

/// One row's worth, read out of the list so no guard is held while
/// rendering, and nothing of the link carried.
#[derive(Clone, PartialEq)]
struct Row {
    tag: String,
    shown: String,
    from: String,
    forgotten: Option<String>,
}

/// A line under the field: what was just done, or why not.
#[derive(Clone, PartialEq)]
enum Notice {
    Done(String),
    Refused(&'static str),
}

/// The section. `me`: our endpoint id, which the invite lists as a host
/// while we host the rooms we join. `open`: whether the window shows.
#[component]
pub fn BackupRelays(
    local: Arc<PeerStats>,
    backups: Backups,
    recent: Signal<RecentRooms>,
    status: Signal<RemoteStatus>,
    participants: Signal<Vec<Participant>>,
    me: String,
    open: bool,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut notice = use_signal(|| Option::<Notice>::None);
    // A refused removal, under the row it was for.
    let mut row_notice = use_signal(|| Option::<(String, &'static str)>::None);
    let reach = use_signal(Sample::default);
    let roster = use_hook(Roster::default);
    if let Ok(mut slot) = roster.0.lock() {
        *slot = super::network::roster_of(&participants.read());
    }
    let mut announced = use_signal(|| local.announced_backups());
    let focus = use_context::<KeyFocus>();
    let panel = use_context::<SettingsPanel>();

    // Hidden with the window, the field must not keep a token on screen
    // for the next time it opens.
    use_effect(move || {
        if !(panel.open)() {
            if !draft.peek().is_empty() {
                draft.set(String::new());
            }
            if notice.peek().is_some() {
                notice.set(None);
            }
        }
    });
    // Nor carry one pasted for one room into the next.
    use_effect(move || {
        let _ = (backups.room)();
        if !draft.peek().is_empty() {
            draft.set(String::new());
        }
        if notice.peek().is_some() {
            notice.set(None);
        }
        if row_notice.peek().is_some() {
            row_notice.set(None);
        }
    });
    // The field going with the tab or the call sends no blur.
    use_drop(move || focus.typing_gone());

    let add = use_callback(move |()| {
        let typed = draft.peek().trim().to_string();
        if typed.is_empty() {
            return;
        }
        match backups.edit.call(BackupEdit::Add(typed)) {
            Ok(done) => {
                draft.set(String::new());
                notice.set(Some(Notice::Done(if done.replaced {
                    format!("Replaced the link for {}.", done.tag)
                } else {
                    format!("Added {}.", done.tag)
                })));
            }
            Err(refusal) => notice.set(Some(Notice::Refused(refusal.message()))),
        }
    });

    let room = (backups.room)();
    let place = situation(&status.read(), room.as_deref());
    let now = crate::recent::now();
    let (states, carrying, names) = reach.read().clone();
    let rows: Vec<Row> = backups
        .listed
        .read()
        .iter()
        .map(|kept| Row {
            tag: kept.tag(),
            shown: kept.shown(),
            from: origin(kept.told_by(), kept.told_by().and_then(|id| names.get(id)).map(String::as_str)),
            forgotten: forgotten(kept.heard_at(), now),
        })
        .collect();
    let remembered = room
        .as_deref()
        .is_some_and(|key| recent.read().rooms().iter().any(|entry| entry.key() == key));
    // Kept with the room and set aside by the switch, counted only while it
    // is off.
    let aside = if announced() {
        None
    } else {
        room.as_deref().and_then(|key| {
            let kept = recent.read().backups_for(key, now);
            set_aside(kept.iter().filter(|backup| backup.told_by().is_some()).count())
        })
    };

    rsx! {
        div { class: "flex flex-col",
            Heading { text: "Backup relays" }
            p { class: "text-xs text-neutral-500",
                "Each backup is another relay the room can meet on while its relay is down, with its own token. A backup only some members can reach splits the room unless someone hosts."
            }
            SettingRow {
                title: "Use backup relays the room announces",
                first: true,
                description: "Everyone in the room tells the others the backup relays that work for them, link and token, so that someone who joined with an older link can use them too. Anyone in the room can announce any relay, and with this on you connect to it: that relay sees your address and the room's presence, and carries your video only if the call fails over to it: it never holds a standby copy of your video. Off, you use only backups from a link, pass none on, and leave announced ones out of the invites you copy.",
                Switch {
                    on: announced(),
                    onclick: move |_| {
                        let next = !*announced.peek();
                        announced.set(next);
                        backups.announced.call(next);
                    },
                }
            }
            if let Some(text) = why_none(place) {
                p { class: "mt-3 text-sm text-neutral-400", "{text}" }
            } else {
                if open {
                    ReachPoller { local: local.clone(), roster: roster.clone(), reach }
                }
                div { class: "mt-3 flex flex-row items-center gap-2",
                    input {
                        class: "min-w-0 flex-1 rounded-md bg-neutral-800 px-3 py-2 text-sm text-neutral-100",
                        r#type: "text",
                        placeholder: "Paste a relay link for this room, with its token",
                        value: "{draft}",
                        // Shortcuts pause while this has the keyboard: `m`
                        // here is a letter of a link. Noted on the press too,
                        // before blitz moves focus here, so the page's root
                        // does not take it straight back.
                        onmousedown: move |_| focus.set_typing(true),
                        onfocus: move |_| focus.set_typing(true),
                        onblur: move |_| focus.set_typing(false),
                        oninput: move |evt: FormEvent| {
                            // A complaint belongs to what is on screen.
                            if notice.peek().is_some() {
                                notice.set(None);
                            }
                            draft.set(evt.value());
                        },
                        onkeydown: move |evt: KeyboardEvent| {
                            // Enter arrives as a named key or as a newline
                            // character depending on the platform's IME path.
                            let is_enter = matches!(evt.key(), Key::Enter)
                                || matches!(evt.key(), Key::Character(ref s) if s == "\n");
                            if is_enter {
                                evt.prevent_default();
                                add.call(());
                            }
                        },
                    }
                    Button {
                        size: Size::Small,
                        disabled: draft.read().trim().is_empty(),
                        onclick: move |_| add.call(()),
                        "Add"
                    }
                }
                {
                    match notice() {
                        Some(Notice::Done(text)) => rsx! { span { class: "mt-1 text-xs text-neutral-400", "{text}" } },
                        Some(Notice::Refused(text)) => rsx! { span { class: "mt-1 text-xs text-red-400", "{text}" } },
                        None => rsx! {},
                    }
                }
                if rows.is_empty() {
                    p { class: "mt-3 text-sm text-neutral-500", "None yet: the room meets only on its relay." }
                }
                if let Some(text) = aside {
                    p { class: "mt-2 text-xs text-neutral-500", "{text}" }
                }
                for row in rows {
                    div { key: "{row.tag}", class: "mt-2 flex flex-row items-center gap-3 border-t border-neutral-800 pt-2",
                        div { class: "flex min-w-0 flex-1 flex-col gap-0.5",
                            div { class: "flex min-w-0 flex-row items-center gap-2",
                                span { class: "shrink-0 whitespace-nowrap text-sm text-neutral-100", "{row.tag}" }
                                span { class: "min-w-0 truncate text-xs text-neutral-500", "{row.shown}" }
                            }
                            span { class: "min-w-0 truncate text-xs text-neutral-500", "{row.from}" }
                            if let Some(when) = &row.forgotten {
                                span { class: "text-xs text-amber-400", "{when}" }
                            }
                            if let Some((_, text)) = row_notice().filter(|(tag, _)| *tag == row.tag) {
                                span { class: "text-xs text-red-400", "{text}" }
                            }
                        }
                        {
                            let (word, class) = said(&row.tag, states.get(&row.tag).copied(), carrying.as_deref());
                            rsx! { span { class: class, "{word}" } }
                        }
                        Button {
                            size: Size::Small,
                            onclick: {
                                let tag = row.tag.clone();
                                move |_| match backups.edit.call(BackupEdit::Remove(tag.clone())) {
                                    Ok(_) => {
                                        row_notice.set(None);
                                        notice.set(None);
                                    }
                                    Err(refusal) => row_notice.set(Some((tag.clone(), refusal.message()))),
                                }
                            },
                            "Remove"
                        }
                    }
                }
                div { class: "mt-4 flex flex-row items-center gap-4",
                    span { class: "min-w-0 flex-1 text-xs text-neutral-500",
                        if remembered {
                            "Copies a link to this room carrying its backup relays and their tokens, for people who should join it."
                        } else {
                            "The room's invite can be copied once the room has held for a few seconds."
                        }
                    }
                    // **Built on the click, never rendered**: the invite
                    // carries the token, every host's door and every
                    // backup's token. Lists us only while we host the rooms
                    // we join.
                    Button {
                        size: Size::Small,
                        disabled: !remembered,
                        onclick: {
                            let local = local.clone();
                            let me = me.clone();
                            move |_| {
                                let Some(key) = backups.room.peek().clone() else { return };
                                let me = Some(me.clone()).filter(|me| !me.is_empty() && local.host_rooms());
                                let invite = recent
                                    .peek()
                                    .rooms()
                                    .iter()
                                    .find(|entry| entry.key() == key)
                                    .map(|entry| entry.invite(me.as_deref(), local.announced_backups()));
                                if let Some(invite) = invite {
                                    copy_to_clipboard(&invite);
                                }
                            }
                        },
                        "Copy invite"
                    }
                }
            }
        }
    }
}

/// Samples how each backup's session is doing, which carries our media and
/// what the people here are called, once a second for as long as it is mounted, and writes `reach` only on a
/// change. Mounted only while the window is open.
#[component]
fn ReachPoller(local: Arc<PeerStats>, roster: Roster, reach: Signal<Sample>) -> Element {
    let stop = use_hook(|| Arc::new(AtomicBool::new(false)));
    use_drop({
        let stop = stop.clone();
        move || stop.store(true, Ordering::Relaxed)
    });
    let mut reach = reach;
    let tx = use_channel(move |next: Sample| {
        if *reach.peek() != next {
            reach.set(next);
        }
    });
    use_hook(move || {
        let spawned = std::thread::Builder::new().name("backup-relays".into()).spawn(move || {
            let mut sent = None;
            loop {
                let next = sampled(&local, &roster);
                if sent.as_ref() != Some(&next) {
                    if tx.unbounded_send(next.clone()).is_err() {
                        return;
                    }
                    sent = Some(next);
                }
                std::thread::sleep(POLL);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
            }
        });
        if let Err(error) = spawned {
            tracing::warn!("could not spawn the backup relays' poller: {error}");
        }
    });
    rsx! {}
}

fn sampled(local: &PeerStats, roster: &Roster) -> Sample {
    let carrying = match local.sending() {
        Some(crate::net::arrival::Sending::Backup(tag)) => Some(tag),
        _ => None,
    };
    let names = roster
        .0
        .lock()
        .map(|people| people.iter().filter_map(|(id, stats)| Some((id.clone(), stats.name()?))).collect())
        .unwrap_or_default();
    (local.backup_reach(), carrying, names)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.tab-secret.signature";

    #[test]
    fn the_section_says_why_there_is_nothing_to_back_up_outside_a_room_on_a_relay() {
        let key = Some("https://relay.example.com:443/team");
        let joining = RemoteStatus::Joining { room: "team".to_string() };
        assert_eq!(situation(&joining, key), Situation::OnRelay);
        assert_eq!(situation(&RemoteStatus::Reconnecting, key), Situation::OnRelay);
        assert_eq!(situation(&RemoteStatus::Idle { me: "me".to_string() }, None), Situation::Outside);
        assert_eq!(situation(&RemoteStatus::Ended, None), Situation::Outside);
        assert_eq!(situation(&RemoteStatus::Loopback, None), Situation::Outside);
        assert_eq!(situation(&RemoteStatus::Binding, None), Situation::Outside);
        assert_eq!(situation(&RemoteStatus::Connected { peer: None }, None), Situation::Direct);
        assert_eq!(situation(&RemoteStatus::Listening { me: "me".to_string() }, None), Situation::Direct);
        let hosted = RemoteStatus::InRoom { room: "team".to_string(), via: None };
        assert_eq!(situation(&hosted, None), Situation::Hosted);
        for place in [Situation::Outside, Situation::Direct, Situation::Hosted] {
            assert!(why_none(place).is_some());
        }
        assert_eq!(why_none(Situation::OnRelay), None);
    }

    #[test]
    fn each_session_is_said_in_one_word_and_carrying_wins() {
        let tag = "relay:59a8c39c";
        assert_eq!(said(tag, Some(Reach::Up), Some(tag)).0, "Carrying your video");
        assert_eq!(said(tag, Some(Reach::Up), Some("relay:00000000")).0, "Connected");
        assert_eq!(said(tag, Some(Reach::Up), None).0, "Connected");
        assert_eq!(said(tag, Some(Reach::Dialling), None).0, "Connecting");
        assert_eq!(said(tag, None, None).0, "Connecting");
        assert_eq!(said(tag, Some(Reach::Draining), None).0, "Going away");
        assert_eq!(said(tag, Some(Reach::Retrying), None).0, "Unreachable, trying again");
        assert_eq!(said(tag, Some(Reach::TurnedAway), None).0, "Turned away: its token was refused");
        for reach in [None, Some(Reach::Up), Some(Reach::Dialling), Some(Reach::Draining), Some(Reach::Retrying), Some(Reach::TurnedAway)] {
            assert!(said(tag, reach, None).1.starts_with("shrink-0 whitespace-nowrap "));
        }
    }

    #[test]
    fn a_backup_is_said_to_be_forgotten_only_in_its_last_week() {
        let heard = 1_000_000_000;
        assert_eq!(forgotten(heard, heard), None);
        assert_eq!(forgotten(heard, heard + backup::EXPIRES - WARN_BEFORE - 1), None);
        let soon = forgotten(heard, heard + backup::EXPIRES - WARN_BEFORE + 1).unwrap();
        assert_eq!(soon, format!("Forgotten on {} unless heard again", crate::recent::date(heard + backup::EXPIRES)));
        assert_eq!(origin(None, None), "From a link");
        assert_eq!(origin(None, Some("Ana")), "From a link");
        let id = "a".repeat(64);
        let short = crate::name::short(&id);
        assert_eq!(origin(Some(&id), None), format!("Announced by {short}"));
        assert_eq!(origin(Some(&id), Some("Ana")), format!("Announced by {short} (Ana)"));
    }

    #[test]
    fn backups_set_aside_by_the_switch_are_counted_in_words() {
        assert_eq!(set_aside(0), None);
        assert!(set_aside(1).unwrap().starts_with("1 backup relay announced by others is kept"));
        assert!(set_aside(3).unwrap().starts_with("3 backup relays announced by others are kept"));
    }

    #[test]
    fn nothing_a_row_or_a_notice_says_carries_the_link() {
        let main: url::Url = "https://relay.example.com/team?jwt=main".parse().unwrap();
        let kept = backup::Backup::new(&format!("https://b.example.com:4444/secret-room?jwt={TOKEN}"), &main, None, 1).unwrap();
        let row = Row {
            tag: kept.tag(),
            shown: kept.shown(),
            from: origin(kept.told_by(), None),
            forgotten: forgotten(kept.heard_at(), 2),
        };
        let mut said_texts = vec![row.tag, row.shown, row.from, row.forgotten.unwrap_or_default()];
        said_texts.extend(
            [
                backup::Refused::TooLong,
                backup::Refused::NotARelayLink,
                backup::Refused::StrayParts,
                backup::Refused::MainRelay,
                backup::Refused::Already,
                backup::Refused::Full,
                backup::Refused::CarriesTheCall,
                backup::Refused::NoRoom,
            ]
            .map(|refusal| refusal.message().to_string()),
        );
        for text in said_texts {
            assert!(!text.contains(TOKEN) && !text.contains("tab-secret") && !text.contains("secret-room") && !text.contains("jwt"), "{text}");
        }
    }
}
