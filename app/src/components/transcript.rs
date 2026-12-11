//! The transcript panel: what was said, on the right of the call, growing
//! as the transcriber writes; and the bar button that opens it.
//!
//! **Lines are collected from the moment transcription turns on**, not when
//! the panel opens: the call screen listens for the whole run, so opening
//! the panel later shows what was said before. They are cleared when a new
//! call starts, since the file is one per join. What the lines are and how
//! they are ordered, marked and copied is `crate::transcript`, which has no
//! window.
//!
//! **Only the panel reads the lines**, so a line arriving repaints the page
//! without rendering the call screen again. Every signal here is written
//! only when its value changes.
//!
//! **Copying is by clicked lines**, a first and a last, because that is
//! what a person can aim at in a moving list. Blitz also has drag-selection
//! of text with Cmd/Ctrl-C (read in its source, not relied on); it does not
//! send a click at the end of a drag, so a drag never moves the range.
//!
//! **A program's post is a row of its own look** (a grey border, the tool's
//! name and a `tool` tag), its text below on lines of its own as the program
//! broke it: `whitespace-pre-line`, which blitz hands to parley as
//! preserve-breaks (read in their source, not seen running).
//!
//! **Following the bottom** is in [`Transcript::follow_later`] and
//! [`Transcript::to_bottom`]; the reason it waits is there.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dioxus_native::prelude::dioxus_elements::geometry::PixelsVector2D;
use dioxus_native::prelude::*;
use futures_channel::mpsc::UnboundedSender;

use super::connect::copy_to_clipboard;
use super::{Button, CloseIcon, Size, Tone};
use crate::channel::use_channel;
use crate::net::RemoteStatus;
use crate::transcribe::file::Transcripts;
use crate::transcribe::switch::{Transcription, pausable};
use crate::transcribe::worker::{Event, Status, Transcriber};
use crate::transcript::{Item, Lines, Selection, at_bottom, clock, copy_text, speaker, status_text, tool};

/// How long after a line lands the pane is scrolled to its bottom; see
/// [`Transcript::follow_later`].
const SETTLE: Duration = Duration::from_millis(60);

/// Further than any pane scrolls: a scroll is clamped to what it can.
const FAR: f64 = 1e9;

/// The transcript's state, shared by the call screen, the bar and the panel.
#[derive(Clone, Copy)]
pub struct Transcript {
    lines: Signal<Lines>,
    /// The transcriber's, as last heard.
    pub status: Signal<Status>,
    /// Segments this turn-on dropped unheard while behind.
    dropped: Signal<u64>,
    pub open: Signal<bool>,
    selection: Signal<Selection>,
    /// Whether the pane keeps to its bottom: until the person scrolls up.
    following: Signal<bool>,
    /// Bumped to remount the pane's end marker, whose mount scrolls.
    settled: Signal<u64>,
    pane: Signal<Option<Rc<MountedData>>>,
    settle: Signal<UnboundedSender<()>>,
}

/// Starts listening to the transcriber for the rest of the run, and shares
/// what it hears. Once, in the call screen; `call` is the call's status, to
/// clear the lines when a new call starts.
pub fn use_transcript_provider(transcriber: Arc<Transcriber>, call: Signal<RemoteStatus>) -> Transcript {
    let mut settled = use_signal(|| 0u64);
    let settle_sender = use_channel(move |()| *settled.write() += 1);
    let settle = use_signal(|| settle_sender.clone());
    let mut lines = use_signal(Lines::default);
    let mut status = use_signal(|| Status::Off);
    let mut dropped = use_signal(|| 0u64);
    let open = use_signal(|| false);
    let mut selection = use_signal(Selection::default);
    let following = use_signal(|| true);
    let pane = use_signal(|| None);
    let transcript = use_context_provider(|| Transcript {
        lines,
        status,
        dropped,
        open,
        selection,
        following,
        settled,
        pane,
        settle,
    });

    let events = use_channel({
        let transcriber = transcriber.clone();
        move |event: Event| {
            // The status says behind once per episode; the count grows
            // during it, and is read as each line or change arrives.
            let now_dropped = transcriber.counts().dropped;
            if *dropped.peek() != now_dropped {
                dropped.set(now_dropped);
            }
            match event {
                Event::Status(next) => {
                    if next == Status::Off {
                        transcript.close();
                    }
                    if *status.peek() != next {
                        status.set(next);
                    }
                    return;
                }
                Event::Line(line) => lines.write().insert(line),
                Event::Post(post) => lines.write().post(post),
            }
            let held = *selection.peek();
            let kept = held.kept(&lines.peek());
            if kept != held {
                selection.set(kept);
            }
            if *open.peek() && *following.peek() {
                transcript.follow_later();
            }
        }
    });
    use_hook(|| transcriber.listen(events.clone()));

    // A call starting, from anything that was not one: Preparing may come
    // and go between two looks, so the test is "in a call now, not before".
    let was_in_call = use_hook(|| Rc::new(Cell::new(false)));
    use_effect(move || {
        let now = in_call(&call.read());
        if now && !was_in_call.get() {
            transcript.clear();
        }
        was_in_call.set(now);
    });
    transcript
}

/// Whether the call's status is a call under way or being made.
fn in_call(status: &RemoteStatus) -> bool {
    status.is_cancellable() || status.is_connected()
}

impl Transcript {
    /// Opens or closes the panel, from the bar.
    pub fn toggle(self) {
        if *self.open.peek() {
            self.close();
        } else {
            let (mut open, mut following) = (self.open, self.following);
            open.set(true);
            if !*following.peek() {
                following.set(true);
            }
            self.follow_later();
        }
    }

    /// Closes the panel; the lines stay.
    fn close(self) {
        let (mut open, mut pane) = (self.open, self.pane);
        if *open.peek() {
            open.set(false);
        }
        // The node it names is gone, and its id may be given to another.
        if pane.peek().is_some() {
            pane.set(None);
        }
    }

    /// Clears the marked range; whether there was one. For Esc.
    pub fn clear_selection(self) -> bool {
        let mut selection = self.selection;
        if selection.peek().is_empty() {
            return false;
        }
        selection.set(Selection::default());
        true
    }

    /// Forgets every line, at a new call.
    fn clear(self) {
        let mut lines = self.lines;
        let stale = !lines.peek().is_empty() || lines.peek().trimmed() > 0;
        if stale {
            lines.write().clear();
        }
        self.clear_selection();
    }

    /// Scrolls the pane to its bottom a moment from now, once the new line
    /// has been laid out.
    ///
    /// **Why it waits** (read in blitz's source at the pinned tag, not seen
    /// running): a scroll is clamped to the pane's range as last laid out
    /// (`blitz-dom` `scrolling.rs`, `scroll`), and `onmounted` runs straight
    /// after the page's changes are applied (`dioxus-native-dom`
    /// `flush_queued_mounted_events`), while layout is only worked out when
    /// the window is next drawn (`blitz-shell` `View::redraw`). A scroll from
    /// the new line's own mount stops one line short. So the scroll is sent
    /// back here after [`SETTLE`], which is assumed to be after the draw,
    /// and done from a mount, the only place outside a handler where the
    /// document is free (as for focus, see `keys`). If the hand check finds
    /// it a line behind, this is the one place to change.
    fn follow_later(self) {
        let sender = self.settle.peek().clone();
        if let Some(runtime) = crate::net::runtime::runtime() {
            runtime.spawn(async move {
                tokio::time::sleep(SETTLE).await;
                let _ = sender.unbounded_send(());
            });
        }
    }

    /// Scrolls the pane to its bottom if it is following. From a mount or
    /// a handler only.
    fn to_bottom(self) {
        if !*self.following.peek() {
            return;
        }
        let pane = self.pane.peek().clone();
        if let Some(pane) = pane {
            // Done by the call; the future carries nothing worth waiting for.
            drop(pane.scroll(PixelsVector2D::new(0.0, FAR), ScrollBehavior::Instant));
        }
    }

    /// Follows the bottom again, at once: the layout is current in a
    /// handler.
    fn jump(self) {
        let mut following = self.following;
        following.set(true);
        self.to_bottom();
    }
}

/// One row as drawn, read out of the lines so no borrow outlives it.
struct Row {
    id: u64,
    clock: String,
    speaker: String,
    text: String,
    own: bool,
    /// The class of the speaker's name.
    name_class: &'static str,
    /// A program's post, not speech.
    post: bool,
    marked: bool,
}

/// Our own name's class: the blue of our rows' left border, and not one of
/// [`NAME_COLOURS`].
const OWN_NAME: &str = "font-medium text-blue-300";

/// A program's name's class on its post: grey, so not anyone's colour.
const POST_NAME: &str = "font-medium text-neutral-300";

/// A peer's name's class, by the colour the lines gave them: all light
/// enough to read on the panel, none blue. Whole literals, or Tailwind
/// generates no rule for them.
const NAME_COLOURS: [&str; crate::transcript::COLOURS] = [
    "font-medium text-emerald-300",
    "font-medium text-amber-300",
    "font-medium text-pink-300",
    "font-medium text-violet-300",
    "font-medium text-cyan-300",
    "font-medium text-orange-400",
    "font-medium text-lime-300",
    "font-medium text-rose-400",
];

/// The class a line's speaker's name is drawn with.
fn name_class(colour: Option<usize>) -> &'static str {
    colour.and_then(|at| NAME_COLOURS.get(at)).copied().unwrap_or(OWN_NAME)
}

/// A row's classes. Every row has the left border, so ours line up with
/// the rest.
fn row_class(own: bool, marked: bool) -> &'static str {
    match (own, marked) {
        (false, false) => "cursor-pointer border-l-2 border-transparent px-2 py-1 text-sm leading-snug break-words hover:bg-neutral-800",
        (true, false) => "cursor-pointer border-l-2 border-blue-500 px-2 py-1 text-sm leading-snug break-words hover:bg-neutral-800",
        (false, true) => "cursor-pointer border-l-2 border-transparent bg-blue-900 px-2 py-1 text-sm leading-snug break-words",
        (true, true) => "cursor-pointer border-l-2 border-blue-500 bg-blue-900 px-2 py-1 text-sm leading-snug break-words",
    }
}

/// A post's row: a grey border, never one a speaker has.
fn post_class(marked: bool) -> &'static str {
    if marked {
        "cursor-pointer border-l-2 border-neutral-400 bg-blue-900 px-2 py-1 text-sm leading-snug break-words"
    } else {
        "cursor-pointer border-l-2 border-neutral-400 bg-neutral-800 px-2 py-1 text-sm leading-snug break-words hover:bg-neutral-700"
    }
}

/// "1 line", "3 lines".
fn lines_word(count: usize) -> String {
    if count == 1 { "1 line".to_string() } else { format!("{count} lines") }
}

/// The panel. Where this join's transcript file is, is read at each render:
/// the file is made on the first line, and every line renders the panel.
#[component]
pub fn TranscriptPanel() -> Element {
    let file = use_context::<Arc<Transcripts>>().path();
    let transcript = use_context::<Transcript>();
    let transcription = use_context::<Arc<Transcription>>();
    let Transcript { lines, status, dropped, mut selection, mut following, settled, mut pane, .. } = transcript;
    let mut copied = use_signal(|| None::<usize>);

    let held = *selection.read();
    let (rows, range, trimmed, empty) = {
        let lines = lines.read();
        let range = held.range(&lines);
        let rows: Vec<Row> = lines
            .entries()
            .iter()
            .enumerate()
            .map(|(position, entry)| {
                let marked = range.is_some_and(|(first, last)| (first..=last).contains(&position));
                match &entry.item {
                    Item::Line(line) => Row {
                        id: entry.id,
                        clock: clock(line.started),
                        speaker: speaker(line),
                        text: line.text.clone(),
                        own: line.own,
                        name_class: name_class(lines.colour(line)),
                        post: false,
                        marked,
                    },
                    Item::Post(post) => Row {
                        id: entry.id,
                        clock: clock(post.at),
                        speaker: tool(post),
                        text: post.text.clone(),
                        own: false,
                        name_class: POST_NAME,
                        post: true,
                        marked,
                    },
                }
            })
            .collect();
        (rows, range, lines.trimmed(), lines.is_empty())
    };
    let status_now = status.read().clone();
    let heading = status_text(&status_now, dropped());
    let heading_class = match status_now {
        Status::Failed(_) => "min-w-0 flex-1 truncate text-xs text-red-400",
        Status::Behind | Status::Paused => "min-w-0 flex-1 truncate text-xs text-amber-400",
        _ => "min-w-0 flex-1 truncate text-xs text-neutral-400",
    };
    // The pause, under the Experimental tab's switch: offered only while a
    // model runs, so the switch stays the master. The label says what a
    // click does, and the heading beside it what is happening.
    let paused = status_now == Status::Paused;
    let can_pause = pausable(&status_now);
    let listening = matches!(status_now, Status::On | Status::Behind);
    let marked = range.map(|(first, last)| last - first + 1);
    let hint = match (copied(), marked) {
        (Some(count), _) => format!("Copied {}", lines_word(count)),
        (None, Some(_)) if held.waiting() => "Now click the last line".to_string(),
        (None, Some(count)) => format!("{} marked", lines_word(count)),
        (None, None) => "Click a first and a last line to copy them".to_string(),
    };
    let tick = settled();
    let has_file = file.is_some();

    let copy_marked = move |_| {
        let count = {
            let lines = lines.peek();
            let Some((first, last)) = selection.peek().range(&lines) else { return };
            copy_to_clipboard(&copy_text(lines.entries().range(first..=last)));
            last - first + 1
        };
        copied.set(Some(count));
    };
    let copy_all = move |_| {
        let count = {
            let lines = lines.peek();
            copy_to_clipboard(&copy_text(lines.entries()));
            lines.entries().len()
        };
        copied.set(Some(count));
    };

    rsx! {
        // Out of flow, in the room the container's padding leaves; see
        // `layout`. The margins match the cards'.
        div { class: "absolute bottom-1.5 right-0 top-1.5 flex w-80 flex-col overflow-hidden rounded-lg border border-neutral-800 bg-neutral-900",
            div { class: "flex shrink-0 flex-row items-center gap-2 border-b border-neutral-800 px-3 py-2",
                span { class: "shrink-0 text-sm font-medium text-neutral-100", "Transcript" }
                span { class: heading_class, "{heading}" }
                if can_pause {
                    Button {
                        size: Size::Small,
                        tone: if paused { Tone::Primary } else { Tone::Secondary },
                        onclick: move |_| transcription.set_paused(!paused),
                        if paused { "Resume" } else { "Pause" }
                    }
                }
                button {
                    class: "flex h-7 w-7 shrink-0 items-center justify-center rounded-full text-white hover:bg-neutral-800",
                    onclick: move |_| transcript.toggle(),
                    CloseIcon {}
                }
            }
            if let Some(path) = file {
                div { class: "flex shrink-0 flex-row items-center gap-2 border-b border-neutral-800 px-3 py-1.5",
                    span { class: "min-w-0 flex-1 truncate text-xs text-neutral-500", "Saved to {path.display()}" }
                    Button {
                        size: Size::Small,
                        onclick: {
                            let path = path.display().to_string();
                            move |_| copy_to_clipboard(&path)
                        },
                        "Copy path"
                    }
                }
            }
            div {
                // `overflow-x-hidden`: one pixel too wide and blitz grows a
                // bar along the bottom too.
                class: "min-h-0 flex-1 overflow-y-auto overflow-x-hidden py-1",
                onmounted: move |event| pane.set(Some(event.data())),
                onscroll: move |event| {
                    let data = event.data();
                    let at = at_bottom(data.scroll_top(), f64::from(data.scroll_height()));
                    if *following.peek() != at {
                        following.set(at);
                    }
                },
                if trimmed > 0 {
                    div { class: "px-3 py-1 text-xs text-neutral-500",
                        if has_file {
                            "{lines_word(trimmed as usize)} before these are in the file only"
                        } else {
                            "{lines_word(trimmed as usize)} before these are no longer shown"
                        }
                    }
                }
                if empty && listening {
                    div { class: "px-3 py-2 text-sm text-neutral-500", "Listening. Nothing said yet." }
                }
                for row in rows {
                    div {
                        key: "{row.id}",
                        class: if row.post { post_class(row.marked) } else { row_class(row.own, row.marked) },
                        onclick: move |_| {
                            let next = selection.peek().click(row.id);
                            selection.set(next);
                            if copied.peek().is_some() {
                                copied.set(None);
                            }
                        },
                        // The gaps are no-break spaces in the text: a margin
                        // on an inline span does nothing in blitz (seen:
                        // time, name and text ran together).
                        span { class: "text-xs text-neutral-500", "{row.clock}\u{a0}\u{a0}" }
                        if row.post {
                            span { class: row.name_class, "{row.speaker}\u{a0}" }
                            span { class: "text-xs uppercase text-neutral-400", "tool" }
                            // On lines of its own, as the program broke it.
                            div { class: "whitespace-pre-line text-neutral-200", "{row.text}" }
                        } else {
                            span { class: row.name_class, "{row.speaker}\u{a0}\u{a0}" }
                            span { class: "text-neutral-200", "{row.text}" }
                        }
                    }
                }
                // Remounted at each settle, to scroll from its mount; see
                // `Transcript::follow_later`.
                for tick in std::iter::once(tick) {
                    div { key: "{tick}", class: "h-0", onmounted: move |_| transcript.to_bottom() }
                }
            }
            if !following() {
                div { class: "flex shrink-0 justify-center border-t border-neutral-800 py-1.5",
                    Button { size: Size::Small, onclick: move |_| transcript.jump(), "Jump to latest" }
                }
            }
            div { class: "flex shrink-0 flex-row flex-wrap items-center gap-2 border-t border-neutral-800 px-3 py-2",
                span { class: "min-w-0 flex-1 truncate text-xs text-neutral-400", "{hint}" }
                if range.is_some() {
                    Button { size: Size::Small, onclick: copy_marked, "Copy" }
                    Button {
                        size: Size::Small,
                        onclick: move |_| {
                            transcript.clear_selection();
                            copied.set(None);
                        },
                        "Clear selected"
                    }
                }
                Button { size: Size::Small, disabled: empty, onclick: copy_all, "Copy all" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_any_state_from_preparing_to_connected() {
        assert!(in_call(&RemoteStatus::Preparing));
        assert!(in_call(&RemoteStatus::Joining { room: "r".to_string() }));
        assert!(in_call(&RemoteStatus::Reconnecting));
        assert!(in_call(&RemoteStatus::Connected { peer: None }));
        assert!(!in_call(&RemoteStatus::Ended));
        assert!(!in_call(&RemoteStatus::Idle { me: String::new() }));
        assert!(!in_call(&RemoteStatus::Loopback));
    }

    #[test]
    fn counts_of_lines_read_naturally() {
        assert_eq!(lines_word(1), "1 line");
        assert_eq!(lines_word(3), "3 lines");
    }
}
