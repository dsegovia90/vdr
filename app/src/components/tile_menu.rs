//! The menu under a peer's tile label: how loud they are played, join their
//! subroom, invite them to ours, mute their microphone, and, with moving the
//! call switched on in the Topology tab, move the call to them when they host
//! the room, or back to the relay from the tile of the host it is on.
//!
//! Their volume is ours alone: it changes what we hear of them and nothing
//! goes on the wire. It is remembered by their endpoint id, across calls.
//!
//! Joining is local and instant: subrooms are open, so it only sets our own
//! room. Inviting and muting are requests said in our presence document and
//! acted on by the addressee (`net::call`); nothing here waits for them.
//!
//! The label itself is the trigger and lives in `tile`; this is the layer and
//! panel, placed beside the label rather than inside it, so a click on an item
//! does not bubble to the label and reopen the menu.

use std::sync::Arc;

use dioxus_native::prelude::*;

use super::Rooms;
use super::device_menu::OpenMenu;
use super::keys::Hotkeys;
use super::subroom::{HINT, join};
use crate::audio::Controls;
use crate::hotkeys::Action;
use crate::net::{Ask, PeerStats};
use crate::settings::Settings;

/// The volume track's width in pixels: `w-40`. The two must change together.
///
/// Sized to fit the panel: `w-48` less its `p-1` and the row's `px-2.5`
/// leaves 164 px.
const TRACK: f64 = 160.0;

/// How close to 100% a drag lands on exactly 100%, in percent: the default
/// is otherwise hard to hit again by hand on a 160 px track.
const SNAP: u16 = 4;

/// The percentage at `x` px along the track, `0..=200`, snapped to 100
/// near it.
pub(super) fn percent_at(x: f64) -> u16 {
    let percent = if x.is_finite() { (x / TRACK * 200.0).round().clamp(0.0, 200.0) as u16 } else { 100 };
    if percent.abs_diff(100) <= SNAP { 100 } else { percent }
}

/// How near the end of the fill, in pixels either side, the pointer counts
/// as on the part that slides.
const GRIP: f64 = 8.0;

/// Where the part that slides starts and ends, in px along the track, for a
/// volume of `percent`: there a press drags from where the volume is,
/// anywhere else it jumps to the pointer, and the cursor says which.
pub(super) fn grip(percent: u16) -> (f64, f64) {
    let end = f64::from(percent.min(200)) / 200.0 * TRACK;
    ((end - GRIP).max(0.0), (end + GRIP).min(TRACK))
}

/// Seconds since the Unix epoch, for when a volume was set. A clock before
/// 1970 is read as the epoch, which only makes that entry the first to go.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

/// One thing the menu offers.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// Go to their subroom, by name.
    Join(String),
    /// Ask them to come to ours.
    Invite,
    /// Ask their client to turn their microphone off.
    Mute,
    /// Move the call to them, a host: said in our presence, followed by
    /// everyone who has moving the call switched on.
    MoveHere,
    /// Move the call off them, back to the relay (or a host while the relay
    /// is unreachable). Offered where it was moved, because that is where
    /// people look for the way back.
    MoveBack,
}

/// Which move, if any, `who`'s menu offers: back to the relay when the call
/// is on them, here when they host it and it is not, nothing while moving
/// the call is switched off. Back is offered even if they have stopped
/// hosting, since the call is still said to be on them.
pub(super) fn move_item(move_calls: bool, they_host: bool, call_on: Option<&str>, who: &str) -> Option<Item> {
    if !move_calls {
        None
    } else if call_on == Some(who) {
        Some(Item::MoveBack)
    } else if they_host {
        Some(Item::MoveHere)
    } else {
        None
    }
}

/// What applies, given their room, ours, whether their mic is on, and the
/// move [`move_item`] offers. Inapplicable items are left out rather than
/// greyed.
pub(super) fn items(theirs: Option<&str>, ours: Option<&str>, their_mic: bool, moving: Option<Item>) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(room) = theirs {
        if Some(room) != ours {
            items.push(Item::Join(room.to_string()));
        }
    }
    if theirs != ours {
        items.push(Item::Invite);
    }
    if their_mic {
        items.push(Item::Mute);
    }
    items.extend(moving);
    items
}

/// The page's [`OpenMenu`] name for `who`'s tile. No bar menu's name has a
/// colon, so it cannot collide with one.
pub(super) fn menu_name(who: &str) -> String {
    format!("tile:{who}")
}

/// Whose tile menu an [`OpenMenu`] name is, if it is one: [`menu_name`]
/// read back, for the keys that act on the open menu's person.
pub(super) fn menu_owner(name: &str) -> Option<&str> {
    name.strip_prefix("tile:").filter(|who| !who.is_empty())
}

/// Does what a menu item says, for `who`'s menu: shared by a click on the
/// item and its key. Only Join and Invite have keys.
pub(super) fn act(
    item: &Item,
    local: &PeerStats,
    rooms: Signal<std::collections::BTreeMap<String, Option<String>>>,
    me: &str,
    who: &str,
) {
    match item {
        Item::Join(room) => {
            join(local, rooms, me, Some(room.clone()));
            tracing::info!("joined {room}, {who}'s subroom");
        }
        Item::Invite => {
            local.ask(who, Ask::Invite);
            tracing::info!("asked {who}: {:?}", Ask::Invite);
        }
        Item::Mute => {
            local.ask(who, Ask::Mute);
            tracing::info!("asked {who}: {:?}", Ask::Mute);
        }
        Item::MoveHere => local.move_call(Some(who.to_string()), me),
        Item::MoveBack => local.move_call(None, me),
    }
}

#[derive(Clone, PartialEq, Props)]
pub struct TileMenuProps {
    /// Whose tile this is, by endpoint id.
    pub who: String,
    /// What they call themselves, if anything. With one, the menu also
    /// shows their short id: a name is only a claim, and two people can
    /// make the same one.
    pub name: Option<String>,
    /// Their subroom, as their tile last sampled it.
    pub their_room: Option<String>,
    /// Whether their microphone is on.
    pub their_mic: bool,
    /// Their connection in one line, when they report it and our
    /// connection report is on. A line rather than a tooltip on the bars,
    /// since blitz has no tooltips.
    pub connection: Option<String>,
    /// The move offered on their tile, from [`move_item`].
    pub moving: Option<Item>,
    /// Our subroom, from the page's [`Rooms`].
    pub our_room: Option<String>,
    /// Ourselves: where requests are recorded, and our room is set.
    pub local: Arc<PeerStats>,
    /// Our key in [`Rooms`].
    pub me: String,
    /// Where their volume is set for their audio to read.
    pub audio: Arc<Controls>,
}

#[component]
pub fn TileMenu(props: TileMenuProps) -> Element {
    let OpenMenu(mut current) = use_context::<OpenMenu>();
    let Rooms(rooms) = use_context::<Rooms>();
    let name = menu_name(&props.who);
    let open = current.read().as_deref() == Some(name.as_str());

    // **Closed when the tile goes**, so a peer who leaves and returns does
    // not come back with their menu open. The page may be going too.
    use_drop({
        let name = name.clone();
        move || {
            if let Ok(mut current) = current.try_write() {
                if current.as_deref() == Some(name.as_str()) {
                    *current = None;
                }
            }
        }
    });

    // Only this menu sets their volume, so it is read once and then kept
    // here as it changes.
    let mut volume = use_signal({
        let audio = props.audio.clone();
        let who = props.who.clone();
        move || (audio.peer_volume(&who) * 100.0).round() as u16
    });
    let mut dragging = use_signal(|| false);
    let set_volume = {
        let audio = props.audio.clone();
        let who = props.who.clone();
        move |percent: u16| {
            audio.set_peer_volume(&who, percent as f32 / 100.0);
            volume.set(percent);
        }
    };
    let save = {
        let who = props.who.clone();
        move |percent: u16| {
            let who = who.clone();
            tracing::info!("set {who}'s volume to {percent}%");
            Settings::update(move |settings| settings.set_peer_volume(&who, percent, now_secs()));
        }
    };
    // Saved once, when the drag ends, not on every move.
    let release = {
        let save = save.clone();
        move || {
            if *dragging.peek() {
                dragging.set(false);
                save(*volume.peek());
            }
        }
    };
    let percent = volume();
    let fill = percent / 2;
    let (grip_start, grip_end) = grip(percent);

    let offered = items(props.their_room.as_deref(), props.our_room.as_deref(), props.their_mic, props.moving.clone());
    // The keys as bound now; they act only while this menu is open.
    let Hotkeys(keymap) = use_context::<Hotkeys>();
    let join_hint = keymap.read().chord(Action::TileJoin).map(|chord| chord.hint());
    let invite_hint = keymap.read().chord(Action::TileInvite).map(|chord| chord.hint());
    let invite_to = match props.our_room.as_deref() {
        Some(_) => "Invite to my subroom",
        None => "Invite to main room",
    };

    rsx! {
        // **Mounted always, hidden while closed**, as in `device_menu`: the
        // layer and panel have a positive z-index, and blitz panicked
        // hit-testing such a node after it was removed.
        div {
            class: if open { "fixed inset-0 z-[5]" } else { "hidden fixed inset-0 z-[5]" },
            onclick: move |_| current.set(None),
        }
        // **Opens upward from the label**, as the bar's menus do: `bottom-10`
        // clears the label (`bottom-2`, about 24 px tall, and a gap). Narrower
        // than the bar's menus so it does not leave a narrow tile.
        div {
            class: if open {
                "absolute bottom-10 left-2 z-10 w-48 rounded-lg border border-neutral-700 bg-neutral-900 p-1"
            } else {
                "hidden absolute bottom-10 left-2 z-10 w-48 rounded-lg border border-neutral-700 bg-neutral-900 p-1"
            },
            if let Some(name) = props.name.as_ref() {
                div { class: "flex flex-col px-2.5 pb-1.5 pt-1",
                    span { class: "truncate text-sm text-neutral-100", "{name}" }
                    span { class: "text-xs text-neutral-500", {crate::name::short(&props.who)} }
                }
                div { class: "my-1 h-px bg-neutral-800" }
            }
            if let Some(line) = props.connection.as_ref() {
                div { class: "px-2.5 pb-1.5 pt-1 text-xs text-neutral-400", "{line}" }
                div { class: "my-1 h-px bg-neutral-800" }
            }
            div { class: "flex flex-row items-center gap-2 px-2.5 pt-1.5",
                span { class: "grow text-xs text-neutral-500", "Volume" }
                span { class: "shrink-0 text-xs text-neutral-300", "{percent}%" }
                if percent != 100 {
                    button {
                        class: "shrink-0 whitespace-nowrap rounded px-1.5 text-xs text-neutral-300 hover:bg-neutral-800",
                        onclick: {
                            let mut set_volume = set_volume.clone();
                            let save = save.clone();
                            move |_| {
                                set_volume(100);
                                save(100);
                            }
                        },
                        "Reset"
                    }
                }
            }
            div { class: "px-2.5 pb-2 pt-1",
                // **Hand-built: blitz has no range input**, as in the
                // subroom menu: the track, its fill and this hit area start
                // at the same left edge, so `element_coordinates` gives the
                // same x whichever of them the pointer is over.
                div {
                    class: if dragging() {
                        "relative flex h-5 w-40 shrink-0 cursor-ew-resize flex-row items-center"
                    } else {
                        "relative flex h-5 w-40 shrink-0 cursor-pointer flex-row items-center"
                    },
                    onmousedown: {
                        let mut set_volume = set_volume.clone();
                        move |evt: MouseEvent| {
                            dragging.set(true);
                            set_volume(percent_at(evt.data().element_coordinates().x));
                        }
                    },
                    onmousemove: {
                        let mut set_volume = set_volume.clone();
                        move |evt: MouseEvent| {
                            if *dragging.peek() {
                                set_volume(percent_at(evt.data().element_coordinates().x));
                            }
                        }
                    },
                    onmouseup: {
                        let mut release = release.clone();
                        move |_| release()
                    },
                    // Released outside the slider must not leave it
                    // following the pointer.
                    onmouseleave: {
                        let mut release = release.clone();
                        move |_| release()
                    },
                    div { class: "relative h-2 w-40 rounded-full bg-neutral-700",
                        div {
                            class: "absolute left-0 top-0 h-2 rounded-full bg-blue-500",
                            style: "width: {fill}%",
                        }
                        // Where 100% is, half way along: the right edge of
                        // a clear box that starts at the track's left edge.
                        // A mark placed at the middle would be its own
                        // pointer target, and `element_coordinates` over it
                        // count from its own edge, so a drag crossing it
                        // jumped to nearly zero.
                        div { class: "absolute left-0 -top-0.5 h-3 w-20 border-r-2 border-neutral-300" }
                    }
                    // **The cursor comes from two clear boxes, not from a
                    // class that changes.** Blitz sends the cursor to the
                    // window only when the hovered node changes, so one
                    // element switching its cursor as the pointer moves
                    // along it kept whichever it showed first. The wider
                    // box ends just past the fill and slides; the narrower
                    // one on top ends just short of it and points, like the
                    // track to the right of both. Each starts at the left
                    // edge, as everything here must.
                    div {
                        class: "absolute left-0 top-0 h-5 cursor-ew-resize",
                        style: "width: {grip_end}px",
                    }
                    div {
                        class: if dragging() {
                            "absolute left-0 top-0 h-5 cursor-ew-resize"
                        } else {
                            "absolute left-0 top-0 h-5 cursor-pointer"
                        },
                        style: "width: {grip_start}px",
                    }
                }
            }
            if !offered.is_empty() {
                div { class: "my-1 h-px bg-neutral-800" }
            }
            for item in offered {
                div {
                    key: "{item:?}",
                    class: "cursor-pointer flex flex-row items-center gap-2 rounded px-2.5 py-2 text-sm text-neutral-200 hover:bg-neutral-800",
                    onclick: {
                        let item = item.clone();
                        let local = props.local.clone();
                        let who = props.who.clone();
                        let me = props.me.clone();
                        move |_| {
                            act(&item, &local, rooms, &me, &who);
                            current.set(None);
                        }
                    },
                    match &item {
                        // The room's name comes off the wire, so it may be long.
                        Item::Join(room) => rsx! {
                            span { class: "min-w-0 truncate", "Join {room}" }
                            if let Some(hint) = join_hint.clone() {
                                span { class: HINT, "{hint}" }
                            }
                        },
                        Item::Invite => rsx! {
                            span { "{invite_to}" }
                            if let Some(hint) = invite_hint.clone() {
                                span { class: HINT, "{hint}" }
                            }
                        },
                        Item::Mute => rsx! { "Mute their mic" },
                        Item::MoveHere => rsx! { "Move the call here" },
                        Item::MoveBack => rsx! { "Move the call back to the relay" },
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_name_reads_back_as_its_owner() {
        assert_eq!(menu_owner(&menu_name("3929461daf6e")), Some("3929461daf6e"));
        assert_eq!(menu_owner("subroom"), None);
        assert_eq!(menu_owner("tile:"), None);
    }

    #[test]
    fn the_end_of_the_fill_is_the_part_that_slides() {
        assert_eq!(grip(100), (TRACK / 2.0 - GRIP, TRACK / 2.0 + GRIP));
        // Clipped to the track at either end.
        assert_eq!(grip(0), (0.0, GRIP));
        assert_eq!(grip(200), (TRACK - GRIP, TRACK));
        assert_eq!(grip(900), grip(200));
    }

    #[test]
    fn the_volume_track_fits_the_panel() {
        // `w-48` (192) less `p-1` and the row's `px-2.5` each side.
        const { assert!(TRACK <= 192.0 - 8.0 - 20.0) };
    }

    #[test]
    fn the_track_runs_from_silent_to_double_and_snaps_to_the_default() {
        assert_eq!(percent_at(0.0), 0);
        assert_eq!(percent_at(-20.0), 0);
        assert_eq!(percent_at(TRACK), 200);
        assert_eq!(percent_at(TRACK + 40.0), 200);
        assert_eq!(percent_at(TRACK / 2.0), 100);
        assert_eq!(percent_at(TRACK * 0.25), 50);
        assert_eq!(percent_at(TRACK * 0.75), 150);
        // Within the snap either side lands on exactly 100.
        assert_eq!(percent_at(TRACK * 0.48), 100);
        assert_eq!(percent_at(TRACK * 0.52), 100);
        assert_eq!(percent_at(TRACK * 0.47), 94);
        assert_eq!(percent_at(f64::NAN), 100);
    }

    #[test]
    fn same_room_with_their_mic_on_offers_mute() {
        assert_eq!(items(None, None, true, None), vec![Item::Mute]);
        assert_eq!(items(Some("Attic"), Some("Attic"), true, None), vec![Item::Mute]);
    }

    #[test]
    fn same_room_with_their_mic_off_offers_nothing() {
        assert_eq!(items(Some("Attic"), Some("Attic"), false, None), vec![]);
    }

    #[test]
    fn they_in_a_subroom_we_in_main() {
        assert_eq!(
            items(Some("Kitchen"), None, true, None),
            vec![Item::Join("Kitchen".into()), Item::Invite, Item::Mute]
        );
    }

    #[test]
    fn we_in_a_subroom_they_in_main() {
        assert_eq!(items(None, Some("Kitchen"), true, None), vec![Item::Invite, Item::Mute]);
    }

    #[test]
    fn a_host_offers_moving_the_call_last() {
        assert_eq!(items(None, None, false, Some(Item::MoveHere)), vec![Item::MoveHere]);
        assert_eq!(items(None, None, true, Some(Item::MoveHere)), vec![Item::Mute, Item::MoveHere]);
        assert_eq!(items(None, None, true, Some(Item::MoveBack)), vec![Item::Mute, Item::MoveBack]);
    }

    #[test]
    fn the_host_the_call_is_on_offers_moving_it_back_instead_of_here() {
        assert_eq!(move_item(true, true, Some("a"), "a"), Some(Item::MoveBack));
        // Still the way back after they stop hosting.
        assert_eq!(move_item(true, false, Some("a"), "a"), Some(Item::MoveBack));
    }

    #[test]
    fn another_host_offers_here_and_never_back() {
        assert_eq!(move_item(true, true, Some("a"), "b"), Some(Item::MoveHere));
        assert_eq!(move_item(true, true, None, "b"), Some(Item::MoveHere));
        assert_eq!(move_item(true, false, Some("a"), "b"), None);
        assert_eq!(move_item(true, false, None, "b"), None);
    }

    #[test]
    fn nothing_to_move_while_the_switch_is_off() {
        assert_eq!(move_item(false, true, None, "b"), None);
        assert_eq!(move_item(false, true, Some("a"), "a"), None);
    }

    #[test]
    fn two_different_subrooms() {
        assert_eq!(
            items(Some("Attic"), Some("Loft"), false, None),
            vec![Item::Join("Attic".into()), Item::Invite]
        );
    }
}
