//! The Experimental tab: a switch per feature still being tried out.
//!
//! Each feature has its own switch and its own setting, named for what it
//! does, so one can graduate or go away without touching the others. A
//! feature that graduates takes its switch to the tab about what it changes,
//! with its setting and its default unchanged.
//!
//! Transcribing calls (**off** by default: it needs a model of hundreds of
//! megabytes, and the room is shown that we do it): what everyone says is
//! written down on this computer. The switch, the model and the downloads
//! live in `transcribe::switch`, which outlives this tab; the tab draws what
//! it sends and calls in. Switching on never downloads: with no model on
//! disk, the tab offers the download.
//!
//! Letting programs read the transcript (**off** by default: it hands what
//! everyone says to whatever runs as us): the tool socket, `crate::tools`.
//! Its switch is **disabled, not merely inert**, while transcription is off:
//! there is nothing to read then, and the panel a post would land in is not
//! there, so a switch that seemed to work would mislead. Its saved value is
//! kept meanwhile.

use std::sync::Arc;

use dioxus_native::prelude::*;

use super::Row;
use super::updates::Switch;
use crate::channel::use_channel;
use super::super::{Button, Size, Tone};
use crate::settings::Settings;
use crate::transcribe::doubt;
use crate::transcribe::models::Model;
use crate::transcribe::switch::{Shown, Transcription, View};
use crate::transcribe::worker::Status;
use crate::tools::server::{Serve, Tools, View as ToolsView};

/// Only transcription is still being tried out; the switches that proved
/// themselves live with what they change, in the Network and Topology tabs.
#[component]
pub fn ExperimentalTab() -> Element {
    rsx! {
        div { class: "flex flex-col",
            div { class: "text-lg font-semibold text-neutral-100", "Experimental" }
            p { class: "mt-1 text-sm text-neutral-400",
                "Features still being tried out. They may change or go away."
            }
            div { class: "mt-6 flex flex-col",
                TranscribeCalls {}
                ToolSocket {}
            }
        }
    }
}

/// The switch, a status line while it is on, and a row per model.
#[component]
fn TranscribeCalls() -> Element {
    let transcription = use_context::<Arc<Transcription>>();
    let mut view = use_signal(|| None::<View>);
    // Sent only when what is drawn changes: progress in whole percent.
    let tx = use_channel(move |next: View| view.set(Some(next)));
    use_hook({
        let transcription = transcription.clone();
        move || transcription.watch(tx)
    });
    let Some(now) = view() else { return rsx! {} };
    let chosen = now.chosen;
    let switch = transcription.clone();
    let offer = transcription.clone();
    let status = status_line(&now);
    rsx! {
        Row {
            title: "Transcribe calls",
            first: true,
            description: "Writes down what everyone in the call says, as text. It runs on this computer and nothing is sent anywhere. While it is on, everyone in the call sees a mark on your video.",
            Switch {
                on: now.on,
                onclick: move |_| {
                    // Read into a local first: no read guard is held past here.
                    let on = view.peek().as_ref().is_some_and(|view| view.on);
                    let next = !on;
                    switch.set_on(next);
                    Settings::update(move |settings| settings.transcribe = Some(next));
                },
            }
        }
        if let Some(line) = status {
            Row {
                title: "Status",
                first: false,
                description: line.text,
                notice: line.problem,
                if line.offer {
                    Button {
                        size: Size::Small,
                        tone: Tone::Primary,
                        onclick: move |_| offer.fetch(chosen),
                        "Download"
                    }
                }
            }
        }
        for (model, shown) in now.models.iter().cloned() {
            ModelRow { key: "{model.id}", model, shown, chosen: model.id == chosen.id }
        }
    }
}

/// The tool socket's switch, and where it stands while on.
#[component]
fn ToolSocket() -> Element {
    let tools = use_context::<Arc<Tools>>();
    let transcription = use_context::<Arc<Transcription>>();
    let mut view = use_signal(|| None::<ToolsView>);
    let mut transcribing = use_signal(|| false);
    let tx = use_channel(move |next: ToolsView| view.set(Some(next)));
    // Only whether transcription is on (or was started by `--transcribe`),
    // written when that changes.
    let watched = use_channel(move |next: View| {
        let on = next.on || next.status != Status::Off;
        if *transcribing.peek() != on {
            transcribing.set(on);
        }
    });
    use_hook({
        let tools = tools.clone();
        move || {
            tools.watch(tx);
            transcription.watch(watched);
        }
    });
    let Some(now) = view() else { return rsx! {} };
    let enabled = transcribing();
    let status = tools_status(&now, enabled);
    rsx! {
        Row {
            title: "Let programs read the transcript",
            first: false,
            description: "Opens a socket in vdr's data folder, usable only by you, where a program on this computer can follow the transcript as it is written and post text back. A post is shown only to you, in the transcript panel, and is never sent to the call. Needs Transcribe calls.",
            Switch {
                on: now.on,
                disabled: !enabled,
                onclick: move |_| {
                    // Read into a local first: no read guard is held past here.
                    let on = view.peek().as_ref().is_some_and(|view| view.on);
                    let next = !on;
                    tools.set_on(next);
                    Settings::update(move |settings| settings.tool_socket = Some(next));
                },
            }
        }
        if let Some(line) = status {
            Row { title: "Socket", first: false, description: line.text, notice: line.problem }
        }
    }
}

/// The socket's status row, shown while its switch is on.
fn tools_status(view: &ToolsView, transcribing: bool) -> Option<StatusLine> {
    if !view.on {
        return None;
    }
    let line = |text: String| StatusLine { text, problem: None, offer: false };
    Some(match &view.serve {
        Serve::Serving(path) => line(format!("Programs can connect at {}.", path.display())),
        Serve::Off | Serve::Waiting if !transcribing => line("Starts when Transcribe calls is on.".to_string()),
        Serve::Off | Serve::Waiting => line("Starts when transcription is running.".to_string()),
        Serve::InUse => line("Another copy of vdr is serving this data folder's socket.".to_string()),
        Serve::Failed(reason) => StatusLine {
            text: "The socket could not be opened.".to_string(),
            problem: Some(crate::update::capitalised(reason)),
            offer: false,
        },
    })
}

/// The confidence under which a short line is dropped, stepped up and down,
/// drawn inside the row of a model that gives one.
/// It takes effect on the next line; nothing already written changes.
#[component]
fn DoubtDial() -> Element {
    let transcription = use_context::<Arc<Transcription>>();
    let mut floor = use_signal({
        let transcription = transcription.clone();
        move || transcription.floor()
    });
    let set = move |next: f32| {
        let next = doubt::clean(next);
        transcription.set_floor(next);
        floor.set(next);
        Settings::update(move |settings| settings.transcribe_floor = Some((next * 100.0).round() as u8));
    };
    let (mut down, mut up, mut reset) = (set.clone(), set.clone(), set);
    let now = floor();
    let shown = if now <= 0.0 { "Off".to_string() } else { format!("{now:.2}") };
    rsx! {
        // Under the model's text, past its radio button (`w-4` and `gap-3`).
        div { class: "mt-3 flex flex-row items-center gap-4 pl-7",
            div { class: "flex min-w-0 flex-1 flex-col gap-0.5",
                span { class: "text-sm text-neutral-100", "Leave out made-up short lines" }
                span { class: "text-xs text-neutral-500",
                    "With an open microphone this model can write \"Yeah.\" or \"Okay.\" for a cough or a key. A line of one or two words is left out when the model's confidence in it is under this number. Higher leaves out more, and may lose a real short reply; Off keeps everything. Longer lines are never touched."
                }
            }
            div { class: "flex shrink-0 flex-row items-center gap-2",
                Button {
                    size: Size::Small,
                    onclick: move |_| {
                        // Read into a local first: the guard must be gone
                        // before `set` writes the same signal.
                        let now = *floor.peek();
                        down(doubt::stepped(now, false));
                    },
                    "\u{2212}"
                }
                span { class: "w-10 text-center text-sm tabular-nums text-neutral-100", "{shown}" }
                Button {
                    size: Size::Small,
                    onclick: move |_| {
                        let now = *floor.peek();
                        up(doubt::stepped(now, true));
                    },
                    "+"
                }
                Button { size: Size::Small, onclick: move |_| reset(doubt::FLOOR), "Reset" }
            }
        }
    }
}

/// One model: chosen by a click on it, with its size, where it stands, the
/// line its licence asks for, and what can be done with it.
#[component]
fn ModelRow(model: &'static Model, shown: Shown, chosen: bool) -> Element {
    let transcription = use_context::<Arc<Transcription>>();
    let choose = transcription.clone();
    let act = transcription.clone();
    let (state, problem) = model_state(&shown);
    let size = model.megabytes();
    rsx! {
        div { class: "flex flex-col border-t border-neutral-800 py-3",
        div { class: "flex flex-row items-center gap-4",
            div {
                class: "flex min-w-0 flex-1 cursor-pointer flex-row items-start gap-3",
                onclick: move |_| {
                    if chosen {
                        return;
                    }
                    choose.set_model(model);
                    let id = model.id.to_string();
                    Settings::update(move |settings| settings.transcribe_model = Some(id));
                },
                div {
                    class: if chosen {
                        "mt-0.5 h-4 w-4 shrink-0 rounded-full border-4 border-blue-500 bg-white"
                    } else {
                        "mt-0.5 h-4 w-4 shrink-0 rounded-full border-2 border-neutral-500"
                    },
                }
                div { class: "flex min-w-0 flex-1 flex-col gap-0.5",
                    span { class: "text-sm text-neutral-100", "{model.name}" }
                    span { class: "text-xs text-neutral-500", "{size} MB \u{b7} {state}" }
                    if let Some(problem) = problem {
                        span { class: "text-xs text-red-400", "{problem}" }
                    }
                    span { class: "text-xs text-neutral-600", "{model.attribution}" }
                }
            }
            div { class: "flex shrink-0 flex-row items-center gap-2",
                match shown {
                    Shown::Ready => rsx! {
                        Button { size: Size::Small, onclick: move |_| act.delete(model), "Delete" }
                    },
                    Shown::Downloading(_) => rsx! {
                        Button { size: Size::Small, onclick: move |_| act.cancel(model), "Cancel" }
                    },
                    Shown::Absent | Shown::Failed(_) => rsx! {
                        Button { size: Size::Small, onclick: move |_| act.fetch(model), "Download" }
                    },
                }
            }
        }
        // With the model it belongs to: only one that gives a confidence
        // can be asked how sure it was.
        if model.confident {
            DoubtDial {}
        }
        }
    }
}

/// Where a model stands, in words, and a failure to show in red.
fn model_state(shown: &Shown) -> (String, Option<String>) {
    match shown {
        Shown::Absent => ("not downloaded".to_string(), None),
        Shown::Downloading(percent) => (format!("downloading, {percent}%"), None),
        Shown::Ready => ("downloaded".to_string(), None),
        Shown::Failed(reason) => ("not downloaded".to_string(), Some(reason.clone())),
    }
}

/// The status row: what is said, a reason in red, and whether to offer the
/// chosen model's download.
#[derive(Debug, PartialEq)]
struct StatusLine {
    text: String,
    problem: Option<String>,
    offer: bool,
}

/// Shown only while the switch is on.
fn status_line(view: &View) -> Option<StatusLine> {
    if !view.on {
        return None;
    }
    let name = view.chosen.name;
    let chosen = view.models.iter().find(|(model, _)| model.id == view.chosen.id).map(|(_, shown)| shown);
    let line = |text: String| StatusLine { text, problem: None, offer: false };
    Some(match chosen {
        Some(Shown::Downloading(percent)) => line(format!("Starts when {name} has downloaded ({percent}%).")),
        Some(Shown::Ready) => match &view.status {
            // Between the click and the transcriber's first word.
            Status::Off => line("Starting.".to_string()),
            Status::Loading => line(format!("Loading {name}.")),
            Status::On => line("On.".to_string()),
            Status::Behind => line("On, but this computer is falling behind: some speech is being skipped.".to_string()),
            Status::Paused => line("On, paused from the transcript panel.".to_string()),
            Status::Failed(reason) => StatusLine {
                text: "Transcription could not start.".to_string(),
                problem: Some(crate::update::capitalised(reason)),
                offer: false,
            },
        },
        _ => StatusLine {
            text: format!("{name} needs downloading first: {} MB.", view.chosen.megabytes()),
            problem: None,
            offer: true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::models::{MODELS, default_model};

    fn with(on: bool, shown: Shown, status: Status) -> View {
        let chosen = default_model();
        View {
            on,
            chosen,
            models: MODELS
                .iter()
                .map(|model| (model, if model.id == chosen.id { shown.clone() } else { Shown::Absent }))
                .collect(),
            status,
        }
    }

    #[test]
    fn nothing_is_said_while_off() {
        assert_eq!(status_line(&with(false, Shown::Ready, Status::Off)), None);
        assert_eq!(status_line(&with(false, Shown::Absent, Status::Off)), None);
    }

    #[test]
    fn on_without_a_model_offers_the_download() {
        for shown in [Shown::Absent, Shown::Failed("No network".into())] {
            let line = status_line(&with(true, shown, Status::Off)).expect("said");
            assert!(line.offer, "{line:?}");
            assert!(line.text.contains(" MB"), "{line:?}");
        }
        let line = status_line(&with(true, Shown::Downloading(42), Status::Off)).expect("said");
        assert!(!line.offer);
        assert!(line.text.contains("42%"), "{line:?}");
    }

    #[test]
    fn the_socket_says_where_it_stands_only_while_on() {
        let view = |on, serve| ToolsView { on, serve };
        assert_eq!(tools_status(&view(false, Serve::Off), true), None);
        let serving = tools_status(&view(true, Serve::Serving("/d/tools.sock".into())), true).expect("said");
        assert!(serving.text.contains("/d/tools.sock"), "{serving:?}");
        assert!(tools_status(&view(true, Serve::Waiting), false).unwrap().text.contains("Transcribe calls"));
        assert!(tools_status(&view(true, Serve::InUse), true).unwrap().text.contains("Another copy"));
        let failed = tools_status(&view(true, Serve::Failed("could not open the socket: too long".into())), true).unwrap();
        assert_eq!(failed.problem.as_deref(), Some("Could not open the socket: too long"));
    }

    #[test]
    fn a_failure_says_why_plainly() {
        let line = status_line(&with(true, Shown::Ready, Status::Failed("this processor is too old for transcription".into())))
            .expect("said");
        assert_eq!(line.problem.as_deref(), Some("This processor is too old for transcription"));
        assert!(!line.offer);
        let loading = status_line(&with(true, Shown::Ready, Status::Loading)).expect("said");
        assert!(loading.text.starts_with("Loading"), "{loading:?}");
    }
}
