//! The Topology tab: the room as a map of who links to whom (`room_map`),
//! with its legend, the switch for its motion and what the selected node
//! sends and receives; then the switches for what the room does when its
//! relay stops and for where the call goes.
//!
//! **Mounted only while it can be seen.** The window stays mounted while
//! closed, so the map is mounted only while `open` as well as while this tab
//! is the one shown: mounting it is what asks the room for everyone's routes
//! and starts its redraws, and dropping it is what stops both.
//!
//! **The switches go under the map, not over it.** The map's square is sized
//! against the window's height less the heading and its intro (`room_map`),
//! so that it fits without scrolling; rows above it would push it down past
//! that bound. Below, they are reached by scrolling the pane, which already
//! scrolls.
//!
//! Hosting the rooms we join (**off** by default, because it lends our
//! uplink to other people's video): while in a room, our app also accepts its
//! members directly and says so, and their apps keep that with the room, so
//! it can still meet when its relay is down. A join reads the switch as it
//! starts, so turning it on waits for the next one; turning it off stops
//! serving at once.
//!
//! Marking hosts on their videos (**off** by default: a debugging aid):
//! whoever could host gets a faint border on their tile, and a host carrying
//! the call for us (our media goes through them, or anyone's reaches us
//! through them; on our own tile, we forward for others) a strong one. Only
//! the borders; the routes are read and logged either way, in more detail
//! than a border can say.
//!
//! Keeping a spare route (**on** by default: it costs an announcement, not an
//! upload, and does nothing in a room without hosts): in a room with hosts,
//! our video is also offered through a second way in, priced so nobody uses
//! it until the first goes, so the relay stopping does not take our tile
//! away from everyone for a moment. A join reads it as it goes.
//!
//! Moving the call (**off** by default, because a move sends everyone's
//! video through someone's computer): we follow where the room says the call
//! is, and can move it to a host from that person's tile menu. Off, we
//! neither follow nor say, and our media goes back to the usual order.
//!
//! Each switch sets our own entry at once and saves the setting; nothing here
//! touches the call directly.
//!
//! The room's backup relays follow, as a section of this tab drawn by
//! `backups` (the window puts it after this component), under the map for
//! the same reason as the switches.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dioxus_native::prelude::*;

use super::room_map::RoomMap;
use super::updates::Switch;
use super::{Heading, Row};
use super::super::{Button, Size};
use crate::channel::use_channel;
use crate::net::{Participant, PeerStats};
use crate::settings::Settings;

/// How often the tab looks at where the call is: a move arrives from the
/// network, not from a click here.
const POLL: Duration = Duration::from_secs(1);

#[component]
pub fn TopologyTab(local: Arc<PeerStats>, participants: Signal<Vec<Participant>>, me: String, open: bool) -> Element {
    let routing = local.clone();
    let mover = me.clone();
    rsx! {
        div { class: "flex flex-col",
            div { class: "text-lg font-semibold text-neutral-100", "Topology" }
            // One line at the window's usual width: the square below is sized
            // to fit under it (see `room_map`), and the legend says what the
            // lines mean.
            p { class: "mt-1 text-sm text-neutral-400",
                "Everyone in the room and the relays it meets at, as each of them says it."
            }
            if open {
                RoomMap { local, participants, me }
            }
            Heading { text: "Recovery and rerouting" }
            Routing { local: routing, me: mover }
        }
    }
}

/// Hosting, host borders, the spare route and moving the call. `me`: our
/// endpoint id, which a move we make is said under.
#[component]
fn Routing(local: Arc<PeerStats>, me: String) -> Element {
    let mut hosting = use_signal({
        let local = local.clone();
        move || local.host_rooms()
    });
    let mut routes = use_signal({
        let local = local.clone();
        move || local.show_routes()
    });
    let hosts = local.clone();
    let mut moving = use_signal({
        let local = local.clone();
        move || local.move_calls()
    });
    let mut spare = use_signal({
        let local = local.clone();
        move || local.spare_route()
    });
    let spares = local.clone();
    let mut call_on = use_signal({
        let local = local.clone();
        move || local.call_host()
    });
    // Sampled off the page, and sent only on a change: any message wakes the
    // page, and a woken page repaints the whole window.
    let stop = use_hook(|| Arc::new(AtomicBool::new(false)));
    use_drop({
        let stop = stop.clone();
        move || stop.store(true, Ordering::Relaxed)
    });
    let tx = use_channel(move |next: Option<String>| call_on.set(next));
    use_hook({
        let local = local.clone();
        let stop = stop.clone();
        let first = call_on.peek().clone();
        move || {
            let spawned = std::thread::Builder::new().name("topology-tab".into()).spawn(move || {
                let mut sent = first;
                loop {
                    std::thread::sleep(POLL);
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let next = local.call_host();
                    if next != sent {
                        if tx.unbounded_send(next.clone()).is_err() {
                            return;
                        }
                        sent = next;
                    }
                }
            });
            if let Err(error) = spawned {
                tracing::warn!("could not spawn the topology tab's poller: {error}");
            }
        }
    });
    let where_now = match call_on() {
        None => "On the relay, or wherever the usual order puts it when the relay is down.".to_string(),
        Some(id) => format!(
            "On host {}. Everyone following moves sends their video through that computer. Moving it back puts it on the relay, or on a host while the relay is unreachable.",
            crate::name::short(&id)
        ),
    };
    let movers = local.clone();
    let back = local.clone();
    let marks = local.clone();
    rsx! {
        div { class: "flex flex-col",
            Row {
                title: "Host rooms I'm in",
                first: true,
                description: "While you are in a room, its members can also connect through your computer, and their apps remember how, so the room can still meet if its relay is down. Their video may then travel over your connection and use your upload. Turning it off takes effect at once. Turning it on takes effect at once in a room you joined with it on, and otherwise the next time you join a room.",
                Switch {
                    on: hosting(),
                    onclick: move |_| {
                        let next = !*hosting.peek();
                        hosting.set(next);
                        hosts.set_host_rooms(next);
                        tracing::info!("hosting rooms {}", if next { "on" } else { "off" });
                        Settings::update(move |settings| settings.host_rooms = Some(next));
                    },
                }
            }
            Row {
                title: "Mark hosts on their videos",
                first: false,
                description: "Puts a faint blue border around everyone who could host the room, and a bright, thicker one around a host carrying the call for you: your video goes through them, or someone's reaches you through them. Your own video gets the bright border while you pass other people's video on. A debugging aid; the log says the routes in full.",
                Switch {
                    on: routes(),
                    onclick: move |_| {
                        let next = !*routes.peek();
                        routes.set(next);
                        marks.set_show_routes(next);
                        tracing::info!("host borders {}", if next { "on" } else { "off" });
                        Settings::update(move |settings| settings.show_routes = Some(next));
                    },
                }
            }
            Row {
                title: "Keep a spare route",
                first: false,
                description: "In a room with hosts, also offers your video through a second way into the room, priced so that nobody uses it while the first works. If the relay stops, everyone switches to it at once instead of losing your video for a moment. It uses no upload until it is needed.",
                Switch {
                    on: spare(),
                    onclick: move |_| {
                        let next = !*spare.peek();
                        spare.set(next);
                        spares.set_spare_route(next);
                        tracing::info!("spare route {}", if next { "on" } else { "off" });
                        Settings::update(move |settings| settings.spare_route = Some(next));
                    },
                }
            }
            Row {
                title: "Move the call",
                first: false,
                description: "Follow the call when someone in the room moves it to a host, and move it yourself from a host's name on their video. For testing: while the call is on a host, everyone's video goes through that person's computer.",
                Switch {
                    on: moving(),
                    onclick: move |_| {
                        let next = !*moving.peek();
                        moving.set(next);
                        movers.set_move_calls(next);
                        call_on.set(movers.call_host());
                        tracing::info!("moving the call {}", if next { "on" } else { "off" });
                        Settings::update(move |settings| settings.move_calls = Some(next));
                    },
                }
            }
            if moving() {
                Row {
                    title: "Where the call is",
                    first: false,
                    description: where_now,
                    Button {
                        size: Size::Small,
                        disabled: call_on().is_none() || me.is_empty(),
                        onclick: move |_| {
                            back.move_call(None, &me);
                            call_on.set(back.call_host());
                        },
                        "Move the call back to the relay"
                    }
                }
            }
        }
    }
}
