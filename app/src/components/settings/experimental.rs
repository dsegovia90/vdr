//! The Experimental tab: a switch per feature still being tried out.
//!
//! Each feature has its own switch and its own setting, named for what it
//! does, so one can graduate or go away without touching the others. Each
//! says whether it is on by default; a person changes it for themselves.
//!
//! The connection report (on by default): our presence tells the room how
//! our link is doing and what we get from each person, and the tiles and the
//! Network tab show what everyone else says.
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
//! Moving the call (**off** by default, because a move sends everyone's
//! video through someone's computer): we follow where the room says the call
//! is, and can move it to a host from that person's tile menu. Off, we
//! neither follow nor say, and our media goes back to the usual order.
//!
//! Keeping a spare route (**on** by default: it costs an announcement, not an
//! upload, and does nothing in a room without hosts): in a room with hosts,
//! our video is also offered through a second way in, priced so nobody uses
//! it until the first goes, so the relay stopping does not take our tile
//! away from everyone for a moment. A join reads it as it goes.
//!
//! Transcribing calls (**off** by default: it needs a model of hundreds of
//! megabytes, and the room is shown that we do it): what everyone says is
//! written down on this computer. The switch, the model and the downloads
//! live in `transcribe::switch`, which outlives this tab; the tab draws what
//! it sends and calls in. Switching on never downloads: with no model on
//! disk, the tab offers the download. Under the models, while it is on, the
//! words to know: terms handed to the model with every phrase so it spells
//! them as listed, applied from the next phrase without reloading it.
//!
//! **Off means neither publish nor show.** The flag lives on our own entry,
//! where the presence announcer reads it four times a second (a report
//! already out is withdrawn with the next document), and the tiles and the
//! Network tab read it the same way. Nothing here touches the call.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dioxus_native::prelude::*;

use super::super::keys::{KeyFocus, SettingsPanel};
use super::Row;
use super::updates::Switch;
use crate::channel::use_channel;
use super::super::{Button, Size, Tone};
use crate::net::PeerStats;
use crate::settings::Settings;
use crate::transcribe::models::Model;
use crate::transcribe::switch::{Shown, Transcription, View};
use crate::transcribe::words;
use crate::transcribe::worker::Status;

/// How often the tab looks at where the call is: a move arrives from the
/// network, not from a click here.
const POLL: Duration = Duration::from_secs(1);

/// `me`: our endpoint id, which a move we make is said under.
#[component]
pub fn ExperimentalTab(local: Arc<PeerStats>, me: String) -> Element {
    let mut report = use_signal({
        let local = local.clone();
        move || local.connection_report()
    });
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
            let spawned = std::thread::Builder::new().name("experimental-tab".into()).spawn(move || {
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
                tracing::warn!("could not spawn the experimental tab's poller: {error}");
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
            div { class: "text-lg font-semibold text-neutral-100", "Experimental" }
            p { class: "mt-1 text-sm text-neutral-400",
                "Features still being tried out. They may change or go away."
            }
            div { class: "mt-6 flex flex-col",
                Row {
                    title: "Connection report",
                    description: "Tells everyone in the call how your connection is doing and shows how theirs is, as bars on each video and in the Network tab. Turning it off stops telling the room about your connection and hides theirs.",
                    first: true,
                    Switch {
                        on: report(),
                        onclick: move |_| {
                            let next = !*report.peek();
                            report.set(next);
                            local.set_connection_report(next);
                            tracing::info!("connection report {}", if next { "on" } else { "off" });
                            Settings::update(move |settings| settings.connection_report = Some(next));
                        },
                    }
                }
                Row {
                    title: "Host rooms I'm in",
                    first: false,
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
                TranscribeCalls {}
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
            first: false,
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
        if now.on {
            WordsToKnow { words: now.words.clone(), takes_words: now.takes_words }
        }
    }
}

/// The words to know: a field that adds what is typed on Enter or the
/// button, and each term with a button that removes it. Every change goes
/// to the transcriber at once and to the settings file.
#[component]
fn WordsToKnow(words: Arc<[String]>, takes_words: Option<bool>) -> Element {
    let transcription = use_context::<Arc<Transcription>>();
    let focus = use_context::<KeyFocus>();
    let SettingsPanel { mut recording, .. } = use_context::<SettingsPanel>();
    let mut draft = use_signal(String::new);
    let apply = {
        let transcription = transcription.clone();
        move |next: Vec<String>| {
            transcription.set_words(&next);
            Settings::update(move |settings| settings.transcribe_words = (!next.is_empty()).then_some(next));
        }
    };
    let add = {
        let words = words.clone();
        let apply = apply.clone();
        move || {
            // Read into a local first: no read guard is held past here.
            let typed = draft.peek().clone();
            let next = words::add(&words, &typed);
            if next[..] != words[..] {
                apply(next);
            }
            draft.set(String::new());
        }
    };
    let full = words.len() >= words::COUNT_MAX;
    rsx! {
        div { class: "flex flex-col gap-2 border-t border-neutral-800 py-3",
            div { class: "flex flex-col gap-0.5",
                span { class: "text-sm text-neutral-100", "Words to know" }
                span { class: "text-xs text-neutral-500",
                    "Names and terms the transcript should spell right. One per line or separated by commas. Write them as they should appear."
                }
                if takes_words == Some(false) {
                    span { class: "text-xs text-amber-400", "This model does not use the list." }
                }
                if full {
                    span { class: "text-xs text-amber-400", "The list is full: {words::COUNT_MAX} terms at most." }
                }
            }
            div { class: "flex flex-row items-center gap-2",
                input {
                    class: "min-w-0 flex-1 rounded-md bg-neutral-800 px-3 py-2 text-sm text-neutral-100",
                    r#type: "text",
                    placeholder: "Parakeet, MoQ, Dioxus",
                    value: "{draft}",
                    // Shortcuts pause while this has the keyboard, as for the
                    // display name: `m` here is a letter of a word. Noted on
                    // the press too, before blitz moves focus here, so the
                    // page's root does not take it straight back.
                    onmousedown: move |_| {
                        if recording.peek().is_some() {
                            recording.set(None);
                        }
                        focus.set_typing(true);
                    },
                    onfocus: move |_| focus.set_typing(true),
                    onblur: move |_| focus.set_typing(false),
                    oninput: move |evt: FormEvent| draft.set(evt.value()),
                    onkeydown: {
                        let mut add = add.clone();
                        move |evt: KeyboardEvent| {
                            // Enter arrives as a named key or as a newline
                            // character depending on the platform's IME path.
                            let is_enter = matches!(evt.key(), Key::Enter)
                                || matches!(evt.key(), Key::Character(ref s) if s == "\n");
                            if is_enter {
                                evt.prevent_default();
                                add();
                            }
                        }
                    },
                }
                Button {
                    size: Size::Small,
                    disabled: full,
                    onclick: {
                        let mut add = add.clone();
                        move |_| add()
                    },
                    "Add"
                }
            }
            if !words.is_empty() {
                // Wrapped rows of chips; spacing by gap, since a margin on an
                // inline element does nothing in blitz.
                div { class: "flex flex-row flex-wrap gap-2",
                    for term in words.iter().cloned() {
                        div {
                            key: "{term}",
                            class: "flex flex-row items-center gap-1 rounded-md bg-neutral-800 py-0.5 pl-2 pr-0.5",
                            span { class: "text-sm text-neutral-100", "{term}" }
                            Button {
                                size: Size::Small,
                                onclick: {
                                    let words = words.clone();
                                    let apply = apply.clone();
                                    let term = term.clone();
                                    move |_| apply(without(&words, &term))
                                },
                                "\u{d7}"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `words` without `term`. By the term, not its place: the terms are
/// unique, and a place could have moved since the button was drawn.
fn without(words: &[String], term: &str) -> Vec<String> {
    words.iter().filter(|kept| *kept != term).cloned().collect()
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
        div { class: "flex flex-row items-center gap-4 border-t border-neutral-800 py-3",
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
            words: Arc::from([]),
            takes_words: None,
        }
    }

    #[test]
    fn removing_takes_only_that_term() {
        let words = vec!["MoQ".to_string(), "iroh".to_string(), "Blitz".to_string()];
        assert_eq!(without(&words, "iroh"), ["MoQ", "Blitz"]);
        assert_eq!(without(&words, "Iroh"), words, "case counts");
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
    fn a_failure_says_why_plainly() {
        let line = status_line(&with(true, Shown::Ready, Status::Failed("this processor is too old for transcription".into())))
            .expect("said");
        assert_eq!(line.problem.as_deref(), Some("This processor is too old for transcription"));
        assert!(!line.offer);
        let loading = status_line(&with(true, Shown::Ready, Status::Loading)).expect("said");
        assert!(loading.text.starts_with("Loading"), "{loading:?}");
    }
}
