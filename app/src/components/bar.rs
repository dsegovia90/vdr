//! The bottom control bar: microphone, camera and screen sharing on the left,
//! what the call is doing in the middle, and settings, the subroom menu and
//! Leave on the right.
//!
//! **Small on purpose.** Everything here used to be full-width rows above and
//! below the video, and in a default-size window they left four people 46
//! pixels of height each. One row of icons gives the grid nearly all of it.

use std::sync::Arc;

use dioxus_native::prelude::*;

use super::{
    CameraIcon, CompactIcon, DeviceMenu, DropdownOption, GearIcon, LeaveIcon, MenuSection, MicControl, OwnShare, SettingsPanel,
    ShareControl, StatsRow, SubroomMenu, Transcript, TranscriptIcon, Updates,
};
use crate::audio::Controls;
use crate::net::{Metrics, PeerStats, RemoteStatus, ShareWish, share_available};
use crate::transcribe::worker::Status as Transcribing;

#[derive(Clone, PartialEq, Props)]
pub struct ControlBarProps {
    /// The microphone, which manages its own device choice.
    pub audio: Arc<Controls>,
    /// Ourselves: the mic toggle records itself here for the room to hear of.
    pub local: Arc<PeerStats>,
    /// Our endpoint id as our own tile has it, for the subroom menu.
    pub me: String,
    /// Whether the camera is on, by the user's choice.
    pub camera_on: bool,
    /// Cameras to choose from, and the chosen one's `value`.
    pub cameras: Vec<DropdownOption>,
    pub camera: Option<String>,
    /// Turns the camera on or off.
    pub on_camera_toggle: EventHandler<()>,
    /// Switches to the camera with this `value`.
    pub on_camera_select: EventHandler<String>,
    /// Looks for cameras again.
    pub on_camera_rescan: EventHandler<()>,
    /// Something wrong with the camera that is not the user's doing.
    pub camera_problem: Option<String>,
    /// What the call is doing.
    pub status: Signal<RemoteStatus>,
    /// Link numbers for the status line.
    pub metrics: Arc<Metrics>,
    /// Leaves the call, or cancels one not yet made.
    pub leave: Callback<()>,
    /// What we want to share; the call serves it.
    pub share: ShareWish,
    /// Whether compact view is on: the bar then lies over the bottom of the
    /// video, shown only while the pointer is over the window.
    pub compact: bool,
    /// In compact view, shown whatever the pointer does: a menu of the bar's
    /// is open, perhaps from a shortcut, and must not be invisible.
    pub revealed: bool,
    /// Turns compact view on or off.
    pub on_compact: EventHandler<()>,
}

#[component]
pub fn ControlBar(props: ControlBarProps) -> Element {
    let status = props.status.read().clone();
    let panel = use_context::<SettingsPanel>();
    let OwnShare(own_share) = use_context::<OwnShare>();
    let (_, share_problem) = own_share();
    // A memo, so download progress does not redraw the bar each percent.
    let update_status = use_context::<Updates>().status;
    let update_dot = use_memo(move || update_status.read().has_update());
    // Only while transcription is not off; a failure is shown in the panel.
    let transcript = use_context::<Transcript>();
    let transcribing = *transcript.status.read() != Transcribing::Off;
    let transcript_open = (transcript.open)();
    let off = !props.camera_on;
    // Only once something is under way: idle, there is nothing to leave, and
    // the connect row at the top is where the next step is.
    let leaving = status.is_cancellable();
    let leave_label = if status.is_connected() { "Leave" } else { "Cancel" };
    let status_class = if status.is_error() {
        "truncate text-xs text-red-400"
    } else {
        "truncate text-xs text-neutral-400"
    };

    // **In compact view the bar is out of flow, over the video**, so showing
    // it never resizes the cards. Hidden until the pointer is over the window:
    // the page's root is the `group`, and blitz gives every ancestor of the
    // hovered element `:hover` and takes it from all of them when the pointer
    // leaves the window (blitz-shell's `PointerLeft`; read in the source).
    // Hidden, not removed: the menus and the microphone's level live in it.
    let outer = match (props.compact, props.revealed) {
        (false, _) => "flex shrink-0 flex-row items-center gap-4 border-t border-neutral-800 pt-3",
        (true, true) => "absolute inset-x-0 bottom-0 flex flex-row items-center gap-4 bg-black/70 px-3 py-2",
        (true, false) => "absolute inset-x-0 bottom-0 hidden group-hover:flex flex-row items-center gap-4 bg-black/70 px-3 py-2",
    };

    rsx! {
        div { class: outer,
            div { class: "flex shrink-0 flex-row items-center gap-3",
                MicControl { audio: props.audio.clone(), local: props.local.clone() }
                div { class: "flex flex-row items-center gap-0.5",
                    button {
                        class: if off {
                            "flex h-10 w-10 items-center justify-center rounded-full bg-red-600 text-white hover:bg-red-500"
                        } else {
                            "flex h-10 w-10 items-center justify-center rounded-full bg-neutral-800 text-white hover:bg-neutral-700"
                        },
                        onclick: move |_| props.on_camera_toggle.call(()),
                        CameraIcon { off }
                    }
                    DeviceMenu {
                        name: "camera",
                        sections: vec![MenuSection {
                            title: "Camera",
                            options: props.cameras.clone(),
                            selected: props.camera.clone(),
                            onchange: props.on_camera_select,
                        }],
                        onrescan: move |_| props.on_camera_rescan.call(()),
                    }
                }
                // Only on a call: loopback and idle have nobody to show it to.
                // And only where this build can capture the screen.
                ShareControl { share: props.share.clone(), shown: status.is_connected() && share_available() }
            }
            // The middle shrinks and truncates first, so the buttons never move.
            div { class: "flex min-w-0 flex-1 flex-row items-center gap-2",
                if let Some(problem) = props.camera_problem.clone() {
                    span { class: "shrink-0 text-xs text-red-400", "{problem} \u{b7}" }
                }
                // Truncated rather than kept whole like the camera's: the
                // permission sentence is long, and the rest is in the log.
                if let Some(problem) = share_problem {
                    span { class: "min-w-0 truncate text-xs text-red-400", "{problem} \u{b7}" }
                }
                span { class: status_class, "{status}" }
                StatsRow { metrics: props.metrics.clone() }
            }
            if transcribing {
                button {
                    class: if transcript_open {
                        "flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-blue-600 text-white hover:bg-blue-500"
                    } else {
                        "flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-neutral-800 text-white hover:bg-neutral-700"
                    },
                    onclick: move |_| transcript.toggle(),
                    TranscriptIcon {}
                }
            }
            // Only on a call, as the view it switches is only there.
            if status.is_connected() {
                button {
                    class: if props.compact {
                        "flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-blue-600 text-white hover:bg-blue-500"
                    } else {
                        "flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-neutral-800 text-white hover:bg-neutral-700"
                    },
                    onclick: move |_| props.on_compact.call(()),
                    CompactIcon { on: props.compact }
                }
            }
            // In every state, idle included: shortcuts can be changed before
            // a call, and the About tab is where the log is.
            button {
                class: "relative flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-neutral-800 text-white hover:bg-neutral-700",
                onclick: move |_| panel.show(),
                GearIcon {}
                // A newer release: the Updates tab says what it is.
                if update_dot() {
                    span { class: "absolute right-0.5 top-0.5 h-2.5 w-2.5 rounded-full bg-blue-500" }
                }
            }
            // Only on a call: before one there is no room to divide.
            SubroomMenu {
                audio: props.audio.clone(),
                local: props.local.clone(),
                me: props.me.clone(),
                shown: status.is_connected(),
            }
            if leaving {
                button {
                    class: "flex h-10 shrink-0 flex-row items-center gap-2 rounded-full bg-red-600 px-4 text-sm text-white hover:bg-red-500",
                    onclick: move |_| props.leave.call(()),
                    LeaveIcon {}
                    "{leave_label}"
                }
            }
        }
    }
}
