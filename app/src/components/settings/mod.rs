//! The settings window: a panel over the dimmed call, tabs down the left,
//! the chosen tab's rows on the right.
//!
//! **A new tab is a [`Tab`] variant and a component.** The rail, the
//! scrolling pane and the closing are the shell's; a tab only draws its rows,
//! with [`Heading`] and [`Row`] for the shared look.
//!
//! **Mounted always, hidden while closed**, as the bar's menus are: it has a
//! positive z-index, and blitz once panicked hit-testing such a node after it
//! was removed. It also keeps the open tab across a close.

mod about;
mod backups;
mod experimental;
mod keyboard;
mod network;
mod profile;
mod room_map;
mod topology;
mod updates;

use std::sync::Arc;

use dioxus_native::prelude::*;

use super::keys::{KeyFocus, SettingsPanel};
use super::{ChartIcon, CloseIcon, FlaskIcon, InfoIcon, KeyboardIcon, PersonIcon, TopologyIcon, UpdateIcon};
use crate::audio::Controls;
use crate::net::{Backups, Metrics, Participant, PeerStats, RemoteStatus};
use crate::recent::RecentRooms;

pub(super) use keyboard::record;
pub(super) use updates::{UpdateBanner, Updates, use_updates_provider};

/// One tab of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tab {
    Profile,
    Keyboard,
    Updates,
    Network,
    Topology,
    Experimental,
    About,
}

impl Tab {
    const ALL: [Tab; 7] = [Tab::Profile, Tab::Keyboard, Tab::Updates, Tab::Network, Tab::Topology, Tab::Experimental, Tab::About];

    fn label(self) -> &'static str {
        match self {
            Tab::Profile => "Profile",
            Tab::Keyboard => "Keyboard",
            Tab::Updates => "Updates",
            Tab::Network => "Network",
            Tab::Topology => "Topology",
            Tab::Experimental => "Experimental",
            Tab::About => "About",
        }
    }

    fn icon(self) -> Element {
        match self {
            // The avatar's figure at the rail's size.
            Tab::Profile => rsx! { PersonIcon { size: 16 } },
            Tab::Keyboard => rsx! { KeyboardIcon {} },
            Tab::Updates => rsx! { UpdateIcon {} },
            Tab::Network => rsx! { ChartIcon {} },
            Tab::Topology => rsx! { TopologyIcon {} },
            Tab::Experimental => rsx! { FlaskIcon {} },
            Tab::About => rsx! { InfoIcon {} },
        }
    }

    /// `open` is whether the window is showing: the window stays mounted
    /// while closed, and the Network and Topology tabs sample only while they
    /// can be seen.
    fn body(self, call: Call, open: bool) -> Element {
        let Call { local, metrics, participants, me, audio, backups, recent, status } = call;
        match self {
            Tab::Profile => rsx! { profile::ProfileTab { local, audio } },
            Tab::Keyboard => rsx! { keyboard::KeyboardTab {} },
            Tab::Updates => rsx! { updates::UpdatesTab {} },
            Tab::Network => rsx! { network::NetworkTab { metrics, local, participants, me, open } },
            // The backup relays after the map and its switches, as a
            // section of the same tab: under the map, whose square is sized
            // to fit above them (see `topology`).
            Tab::Topology => rsx! {
                topology::TopologyTab { local: local.clone(), participants, me: me.clone(), open }
                backups::BackupRelays { local, backups, recent, status, participants, me, open }
            },
            Tab::Experimental => rsx! { experimental::ExperimentalTab {} },
            Tab::About => rsx! { about::AboutTab {} },
        }
    }
}

/// What the tabs need of the call.
#[derive(Clone)]
struct Call {
    local: Arc<PeerStats>,
    metrics: Arc<Metrics>,
    participants: Signal<Vec<Participant>>,
    me: String,
    /// The microphone, whose kept-open switch the Profile tab holds.
    audio: Arc<Controls>,
    /// The room's backup relays, which the Topology tab lists and changes.
    backups: Backups,
    /// Rooms joined before, for the invite the Topology tab copies.
    recent: Signal<RecentRooms>,
    /// What the call is doing, for what the Topology tab offers.
    status: Signal<RemoteStatus>,
}

/// The window. `local` is our own entry, which the Profile tab names and the
/// Network and Topology tabs switch; `metrics` the call's numbers and
/// `participants` everyone else, which the Network and Topology tabs draw;
/// `me` our id; `audio` the microphone, which the Profile tab switches;
/// `backups`, `recent` and `status` the room's backup relays, its invite and
/// whether we are in it, which the Topology tab lists and changes.
#[component]
pub(crate) fn SettingsModal(
    local: Arc<PeerStats>,
    metrics: Arc<Metrics>,
    participants: Signal<Vec<Participant>>,
    me: String,
    audio: Arc<Controls>,
    backups: Backups,
    recent: Signal<RecentRooms>,
    status: Signal<RemoteStatus>,
) -> Element {
    let panel = use_context::<SettingsPanel>();
    let focus = use_context::<KeyFocus>();
    let SettingsPanel { mut tab, .. } = panel;
    // A memo, so download progress does not redraw the rail each percent.
    let update_status = use_context::<Updates>().status;
    let update_dot = use_memo(move || update_status.read().has_update());
    let open = (panel.open)();
    let current = tab();

    rsx! {
        div {
            class: if open {
                "fixed inset-0 z-30 flex items-center justify-center"
            } else {
                "hidden fixed inset-0 z-30 flex items-center justify-center"
            },
            // **The backdrop is a sibling under the panel, not its parent**:
            // a click on it closes, and a click in the panel never reaches it,
            // with no propagation to stop. The bar's menus do the same.
            div {
                class: "absolute inset-0 bg-black/60",
                onclick: move |_| panel.close(focus),
            }
            // Viewport units, not percentages: a percentage height has not
            // resolved reliably in blitz (see the app's root).
            div { class: "relative flex h-[80vh] max-h-[680px] w-[80vw] max-w-[920px] flex-row overflow-hidden rounded-xl border border-neutral-800 bg-neutral-900",
                div { class: "flex w-[200px] shrink-0 flex-col gap-1 border-r border-neutral-800 bg-neutral-950 p-3",
                    div { class: "px-2 pb-3 pt-1 text-base font-semibold text-neutral-100", "Settings" }
                    for item in Tab::ALL {
                        div {
                            key: "{item:?}",
                            // Plain colours, not palette shades, for the icon's
                            // sake: see `icons`.
                            class: if item == current {
                                "flex cursor-pointer flex-row items-center gap-2.5 rounded-md bg-neutral-800 px-2.5 py-2 text-sm text-white"
                            } else {
                                "flex cursor-pointer flex-row items-center gap-2.5 rounded-md px-2.5 py-2 text-sm text-[rgb(163,163,163)] hover:bg-neutral-900"
                            },
                            onclick: move |_| tab.set(item),
                            {item.icon()}
                            span { {item.label()} }
                            // The gear's dot, on the tab it leads to.
                            if item == Tab::Updates && update_dot() {
                                span { class: "ml-auto h-2 w-2 shrink-0 rounded-full bg-blue-500" }
                            }
                        }
                    }
                }
                // The same thumb and track as every scrolling list in the app.
                div { class: "min-w-0 flex-1 overflow-y-auto overflow-x-hidden px-8 py-6 [scrollbar-color:rgb(115,115,115)_rgb(38,38,38)]",
                    {current.body(Call { local: local.clone(), metrics: metrics.clone(), participants, me: me.clone(), audio: audio.clone(), backups, recent, status }, open)}
                }
                // A way out that can be seen: Esc and the backdrop close it
                // too, but neither says so. Over the pane's corner, after it
                // so it is on top. A plain colour for the icon's sake.
                button {
                    class: "absolute right-3 top-3 flex h-8 w-8 cursor-pointer items-center justify-center rounded-md text-[rgb(163,163,163)] hover:bg-neutral-800",
                    onclick: move |_| panel.close(focus),
                    CloseIcon {}
                }
            }
        }
    }
}

/// A section's small capitalised heading. Capitalised in the text rather
/// than with `uppercase`, which is one less thing to depend on the renderer
/// for.
#[component]
fn Heading(text: &'static str) -> Element {
    let text = text.to_uppercase();
    rsx! {
        div { class: "mb-2 mt-6 text-xs font-medium tracking-wider text-neutral-500", "{text}" }
    }
}

/// One setting: its title, a line of description under it, and its control
/// at the right. `first` leaves off the divider above it; `notice` is a line
/// in red under the description, for something just refused.
#[component]
fn Row(
    title: String,
    description: String,
    first: bool,
    #[props(default)] notice: Option<String>,
    children: Element,
) -> Element {
    rsx! {
        div {
            class: if first {
                "flex flex-row items-center gap-4 py-3"
            } else {
                "flex flex-row items-center gap-4 border-t border-neutral-800 py-3"
            },
            div { class: "flex min-w-0 flex-1 flex-col gap-0.5",
                span { class: "text-sm text-neutral-100", "{title}" }
                span { class: "text-xs text-neutral-500", "{description}" }
                if let Some(notice) = notice {
                    span { class: "text-xs text-red-400", "{notice}" }
                }
            }
            div { class: "flex shrink-0 flex-row items-center gap-2", {children} }
        }
    }
}
