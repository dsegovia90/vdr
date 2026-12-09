//! The subroom menu beside Leave: who is in which subroom, one click to join
//! one or go back to the main room, and how loud everyone outside ours is.
//!
//! **A subroom is a name and nothing more.** It is open while someone's
//! presence names it; nobody creates or closes it, so it stops existing when
//! the last person leaves and its name is free again.
//!
//! Which subrooms are open, their order and numbers, and the name a new one
//! takes are `crate::subrooms`, so the keys and this menu cannot disagree.
//!
//! The volume itself is applied in `net::audio`, on every frame, from the same
//! state this menu writes; nothing here tells the audio anything.

use std::collections::BTreeMap;
use std::sync::Arc;

use dioxus_native::prelude::*;

use super::{CaretIcon, SpeakerIcon};
use super::device_menu::OpenMenu;
use super::keys::Hotkeys;
use crate::audio::{Controls, Crosstalk};
use crate::net::PeerStats;
use crate::settings::Settings;
use crate::hotkeys::Action;
use crate::subrooms::{next_free_name, number_at, open_subrooms};

/// This menu's name in the page's [`OpenMenu`].
const NAME: &str = "subroom";

/// The slider track's width in pixels: `w-40`. The two must change together.
///
/// Sized to fit the panel: `w-72` less its padding leaves 260 px for the
/// slider row, which holds this, the percentage (`w-10`), the mute button
/// (`w-8`) and two `gap-3`s.
const TRACK: f64 = 160.0;

/// A shortcut's hint at the end of a menu row: small and quiet, and see-through
/// rather than a shade, so it reads on the selected row's blue as on the
/// panel's black. Shared with the tile menu.
pub(super) const HINT: &str = "ml-auto shrink-0 whitespace-nowrap pl-2 text-xs opacity-60";

/// Everyone's subroom, keyed by endpoint id: `None` is the main room. One map
/// for the page, written by each tile as it samples its person, and read here.
///
/// Up to half a second behind a peer's change, which only the menu sees: the
/// audio reads each peer's own state on every frame instead.
#[derive(Clone, Copy)]
pub struct Rooms(pub Signal<BTreeMap<String, Option<String>>>);

/// Who invites us, to which room (`None` is main), keyed by inviter. Written
/// by our own tile, which already samples our entry, and read here; the same
/// half-second lag as [`Rooms`].
#[derive(Clone, Copy)]
pub struct Invites(pub Signal<BTreeMap<String, Option<String>>>);

/// What everyone else calls themselves, keyed by endpoint id; someone with no
/// name has no entry. Written by each peer's tile, which already samples
/// them, and read wherever a person is named off their own tile: invites,
/// "muted by", the subroom lists, a share's label. The same half-second lag
/// as [`Rooms`]. Shown only: everything else stays keyed on the id.
#[derive(Clone, Copy)]
pub struct Names(pub Signal<BTreeMap<String, String>>);

impl Names {
    /// What to call `id`: their name, or their short id without one.
    pub fn of(names: &BTreeMap<String, String>, id: &str) -> String {
        crate::name::label(names.get(id).map(String::as_str), id)
    }
}

/// The hosts each peer's media passes through on its way to us, keyed by
/// that peer's endpoint id; someone who reaches us directly or only through
/// the relay has no entry. Written by each peer's tile, which already samples
/// their route, and read by every tile: whether a host carries the call for
/// us depends on everyone else's route, not only theirs. Empty while the
/// route switch is off. The same half-second lag as [`Rooms`].
#[derive(Clone, Copy)]
pub struct Through(pub Signal<BTreeMap<String, Vec<String>>>);

/// Whether we are sharing a screen, and why our last share failed. Written by
/// our own tile, which already samples our entry, and read by the bar and the
/// page; the same half-second lag as [`Rooms`], so a share the system ended
/// shows within it.
#[derive(Clone, Copy)]
pub struct OwnShare(pub Signal<(bool, Option<String>)>);

/// Makes the shared [`Rooms`], [`Names`], [`Invites`], [`Through`] and [`OwnShare`]
/// available to the tiles and the menus below.
pub fn use_rooms_provider() {
    use_context_provider(|| Rooms(Signal::new(BTreeMap::new())));
    use_context_provider(|| Names(Signal::new(BTreeMap::new())));
    use_context_provider(|| Invites(Signal::new(BTreeMap::new())));
    use_context_provider(|| Through(Signal::new(BTreeMap::new())));
    use_context_provider(|| OwnShare(Signal::new((false, None))));
}

/// Moves us to `room` (`None` is main). Ours is written straight into the map
/// as well as told to the room, so the bar's button changes on the click
/// rather than at our tile's next sample. Shared by this menu and the tile
/// menus' "Join".
pub(super) fn join(local: &PeerStats, mut rooms: Signal<BTreeMap<String, Option<String>>>, me: &str, room: Option<String>) {
    local.set_room(room.clone());
    rooms.write().insert(me.to_string(), room);
}

/// The out-of-room volume and mute as last set, for the page: the menu writes
/// it, and the tiles outside our subroom dim to match it.
#[derive(Clone, Copy)]
pub struct CrosstalkLevel(pub Signal<Crosstalk>);

/// Makes the shared [`CrosstalkLevel`] available to the menu and the tiles,
/// starting from what the audio holds (the saved setting, by then).
pub fn use_crosstalk_provider(audio: &Controls) {
    let initial = audio.crosstalk();
    use_context_provider(|| CrosstalkLevel(Signal::new(initial)));
}

#[derive(Clone, PartialEq, Props)]
pub struct SubroomMenuProps {
    /// Holds the out-of-room volume and mute.
    pub audio: Arc<Controls>,
    /// Ourselves: choosing a subroom records it here for the room to hear of.
    pub local: Arc<PeerStats>,
    /// Our key in [`Rooms`], the same `who` our own tile has.
    pub me: String,
    /// Whether we are on a call. Off a call the menu is hidden, not removed.
    pub shown: bool,
}

#[component]
pub fn SubroomMenu(props: SubroomMenuProps) -> Element {
    let OpenMenu(mut current) = use_context::<OpenMenu>();
    let Rooms(rooms) = use_context::<Rooms>();
    let shown = props.shown;
    let open = move || shown && current.read().as_deref() == Some(NAME);
    // **Closed when the call goes.** The open flag is the page's, so left set
    // through a reconnect it would bring the panel and its click-away layer
    // back open the moment the call returned.
    use_effect(use_reactive!(|shown| {
        if !shown && current.peek().as_deref() == Some(NAME) {
            current.set(None);
        }
    }));
    let CrosstalkLevel(mut crosstalk) = use_context::<CrosstalkLevel>();
    let mut dragging = use_signal(|| false);

    let Invites(invites) = use_context::<Invites>();
    let Names(names) = use_context::<Names>();
    let names = names.read().clone();
    let map = rooms.read().clone();
    let mine = map.get(&props.me).cloned().flatten();
    // An invite to where we already are is hidden at once, ahead of the
    // inviter's next document withdrawing it.
    let invited: Vec<(String, Option<String>)> = invites
        .read()
        .iter()
        .filter(|(_, room)| **room != mine)
        .map(|(from, room)| (from.clone(), room.clone()))
        .collect();
    let subrooms = open_subrooms(&map);
    let label = mine.clone().unwrap_or_else(|| "Main room".to_string());

    // Ours is written straight into the map as well as told to the room, so
    // the button changes on the click rather than at the tile's next sample.
    let join = {
        let local = props.local.clone();
        let me = props.me.clone();
        move |room: Option<String>| {
            join(&local, rooms, &me, room);
            current.set(None);
        }
    };
    // The keys as bound now, not their defaults; none where unbound. The
    // numbers come from the same order as the rows below, which is the one
    // the keys use (`crate::subrooms`).
    let Hotkeys(keymap) = use_context::<Hotkeys>();
    let keymap = keymap();
    let main_hint = keymap.chord(Action::MainRoom).map(|chord| chord.hint());
    let new_hint = keymap.chord(Action::NewSubroom).map(|chord| chord.hint());
    let new_name = next_free_name(&subrooms.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>());

    let set_volume = {
        let audio = props.audio.clone();
        move |x: f64| {
            audio.set_crosstalk_volume((x / TRACK).clamp(0.0, 1.0) as f32);
            crosstalk.set(audio.crosstalk());
        }
    };
    // Saved once, when the drag ends, not on every move.
    let release = move || {
        if *dragging.peek() {
            dragging.set(false);
            let volume = crosstalk.peek().volume;
            Settings::update(move |settings| settings.crosstalk_volume = Some(volume));
        }
    };

    let now = crosstalk();
    let pct = (now.volume * 100.0).round() as u32;
    let shown = if now.muted { "Muted".to_string() } else { format!("{pct}%") };

    rsx! {
        // **Mounted always, hidden off a call**, for the F9 reason below: the
        // panel and layer under it carry a positive z-index.
        div { class: if props.shown { "relative shrink-0" } else { "hidden relative shrink-0" },
            // Lifted above the click-catching layer for the reason the device
            // menus' ▾ are.
            button {
                class: if open() {
                    "relative z-[6] flex h-10 max-w-48 flex-row items-center gap-1.5 rounded-full bg-neutral-700 px-4 text-sm text-white"
                } else {
                    "relative z-[6] flex h-10 max-w-48 flex-row items-center gap-1.5 rounded-full bg-neutral-800 px-4 text-sm text-white hover:bg-neutral-700"
                },
                onclick: move |_| {
                    let next = if open() { None } else { Some(NAME.to_string()) };
                    current.set(next);
                },
                span { class: "truncate", "{label}" }
                // Someone invites us. Without it an invite is invisible until
                // the menu is opened.
                if !invited.is_empty() {
                    span { class: "h-2 w-2 shrink-0 rounded-full bg-emerald-400" }
                }
                span { class: "flex shrink-0 items-center text-[rgb(163,163,163)]", CaretIcon {} }
            }
            // **Mounted always, hidden while closed -- never removed**, as in
            // `device_menu`: blitz panics hit-testing a removed node that had a
            // positive z-index.
            Fragment {
                div {
                    class: if open() { "fixed inset-0 z-[5]" } else { "hidden fixed inset-0 z-[5]" },
                    onclick: move |_| current.set(None),
                }
                // Anchored right: the button is at the bar's right edge, and a
                // panel growing rightwards would leave the window.
                div {
                    class: if open() {
                        "absolute bottom-full right-0 z-10 mb-2 w-72 rounded-lg border border-neutral-700 bg-neutral-900 p-1"
                    } else {
                        "hidden absolute bottom-full right-0 z-10 mb-2 w-72 rounded-lg border border-neutral-700 bg-neutral-900 p-1"
                    },
                    for (from, room) in invited.iter() {
                        div {
                            key: "invite:{from}",
                            class: "cursor-pointer mb-1 rounded px-2.5 py-2 text-sm bg-emerald-600 text-white",
                            onclick: {
                                let mut join = join.clone();
                                let room = room.clone();
                                move |_| join(room.clone())
                            },
                            {invite_text(room, &Names::of(&names, from))}
                        }
                    }
                    div { class: "px-2.5 pb-1 pt-1.5 text-xs text-neutral-500", "Subrooms" }
                    if subrooms.is_empty() {
                        div { class: "px-2.5 py-2 text-sm text-neutral-500", "None open" }
                    }
                    for (position, (name, members)) in subrooms.iter().enumerate() {
                        div {
                            key: "{name}",
                            class: if mine.as_ref() == Some(name) {
                                "cursor-pointer flex flex-row items-center gap-2 rounded px-2.5 py-2 text-sm bg-blue-600 text-white"
                            } else {
                                "cursor-pointer flex flex-row items-center gap-2 rounded px-2.5 py-2 text-sm text-neutral-200 hover:bg-neutral-800"
                            },
                            onclick: {
                                let mut join = join.clone();
                                let name = name.clone();
                                move |_| join(Some(name.clone()))
                            },
                            // Both come off the wire, so both may be long.
                            span { class: "max-w-28 shrink-0 truncate", "{name}" }
                            span { class: "min-w-0 truncate text-xs opacity-70", {who(members, &props.me, &names)} }
                            if let Some(hint) = number_at(position).and_then(|n| keymap.digit(n)) {
                                span { class: HINT, {hint.hint()} }
                            }
                        }
                    }
                    div {
                        class: if mine.is_none() {
                            "cursor-pointer flex flex-row items-center gap-2 rounded px-2.5 py-2 text-sm bg-blue-600 text-white"
                        } else {
                            "cursor-pointer flex flex-row items-center gap-2 rounded px-2.5 py-2 text-sm text-neutral-200 hover:bg-neutral-800"
                        },
                        onclick: {
                            let mut join = join.clone();
                            move |_| join(None)
                        },
                        span { "Main room" }
                        if let Some(hint) = main_hint {
                            span { class: HINT, "{hint}" }
                        }
                    }
                    div {
                        class: "cursor-pointer flex flex-row items-center gap-2 rounded px-2.5 py-2 text-sm text-neutral-400 hover:bg-neutral-800",
                        onclick: {
                            let mut join = join.clone();
                            move |_| join(Some(new_name.clone()))
                        },
                        span { "New subroom" }
                        if let Some(hint) = new_hint {
                            span { class: HINT, "{hint}" }
                        }
                    }
                    div { class: "my-1 h-px bg-neutral-800" }
                    div { class: "px-2.5 pb-1 pt-1.5 text-xs text-neutral-500", "Everyone outside my subroom" }
                    div { class: "flex flex-row items-center gap-3 px-2.5 py-2",
                        // **Hand-built: blitz has no range input.** It lays out
                        // text inputs and checkboxes only, so `type="range"`
                        // would be an empty box that ignores the pointer.
                        //
                        // The track, its fill and this hit area all start at
                        // the same left edge, so `element_coordinates` gives
                        // the same x whichever of them the pointer is over.
                        div {
                            class: "flex h-5 w-40 shrink-0 flex-row items-center",
                            onmousedown: {
                                let mut set_volume = set_volume.clone();
                                move |evt: MouseEvent| {
                                    dragging.set(true);
                                    set_volume(evt.data().element_coordinates().x);
                                }
                            },
                            onmousemove: {
                                let mut set_volume = set_volume.clone();
                                move |evt: MouseEvent| {
                                    if *dragging.peek() {
                                        set_volume(evt.data().element_coordinates().x);
                                    }
                                }
                            },
                            onmouseup: {
                                let mut release = release;
                                move |_| release()
                            },
                            // Released outside the slider must not leave it
                            // following the pointer.
                            onmouseleave: {
                                let mut release = release;
                                move |_| release()
                            },
                            div { class: "relative h-2 w-40 rounded-full bg-neutral-700",
                                div {
                                    class: if now.muted {
                                        "absolute left-0 top-0 h-2 rounded-full bg-neutral-500"
                                    } else {
                                        "absolute left-0 top-0 h-2 rounded-full bg-blue-500"
                                    },
                                    style: "width: {pct}%",
                                }
                            }
                        }
                        span { class: "w-10 shrink-0 text-right text-xs text-neutral-300", "{shown}" }
                        // Red and white, plain colours: see `icons`.
                        button {
                            class: if now.muted {
                                "flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-red-600 text-white hover:bg-red-500"
                            } else {
                                "flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-neutral-800 text-white hover:bg-neutral-700"
                            },
                            onclick: {
                                let audio = props.audio.clone();
                                move |_| {
                                    let muted = !crosstalk.peek().muted;
                                    audio.set_crosstalk_muted(muted);
                                    crosstalk.set(audio.crosstalk());
                                    Settings::update(move |settings| settings.crosstalk_muted = Some(muted));
                                }
                            },
                            SpeakerIcon { off: now.muted }
                        }
                    }
                }
            }
        }
    }
}

/// An invite's row: where to, and from whom, as [`Names::of`] calls them.
fn invite_text(room: &Option<String>, by: &str) -> String {
    let to = room.as_deref().unwrap_or("main room");
    format!("Join {to} \u{b7} invited by {by}")
}

/// Who is in a subroom, for its row: names or short ids, and "you" for us.
fn who(members: &[String], me: &str, names: &BTreeMap<String, String>) -> String {
    members
        .iter()
        .map(|id| if id == me { "you".to_string() } else { Names::of(names, id) })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_row_fits_the_panel() {
        // `w-72` (288) less `p-1` and the row's `px-2.5` each side is 260;
        // the row is the track, `gap-3`, `w-10`, `gap-3`, the `w-8` button,
        // all `shrink-0`, so an overflow pushes the button outside the border.
        const ROW: f64 = TRACK + 12.0 + 40.0 + 12.0 + 32.0;
        const { assert!(ROW <= 260.0) };
    }

    #[test]
    fn members_are_named_where_they_have_names() {
        let names: BTreeMap<String, String> = [("3929461daf6e".to_string(), "Ada".to_string())].into();
        let members = ["3929461daf6e".to_string(), "573584f2aaaa".to_string(), "me".to_string()];
        assert_eq!(who(&members, "me", &names), "Ada, 573584f2, you");
        assert_eq!(
            invite_text(&None, &Names::of(&names, "573584f2aaaa")),
            "Join main room \u{b7} invited by 573584f2"
        );
    }
}
