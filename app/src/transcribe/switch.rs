//! The "Transcribe calls" switch: what it, the chosen model and the models
//! on disk add up to, and the one place that turns the transcriber on and
//! off for them.
//!
//! **It outlives the settings window.** A download started from the tab
//! still turns transcription on when it finishes after the window has
//! closed, so the decision is made here, as the models' states arrive, not
//! in the tab. The tab only draws a [`View`] and calls in.
//!
//! **Switching on never downloads.** A model is hundreds of megabytes; with
//! none on disk the switch stays on and the tab offers the download, which
//! takes a click of its own.
//!
//! **A failed start leaves the switch on.** The status says why (a processor
//! too old, a file that would not load), and the room is told nothing,
//! because the transcriber's own status is what our entry is set from.
//! Turning it off and on again, or choosing another model, tries again.
//!
//! **`--transcribe` holds until the switch is touched**, so a test run with
//! the flag is not stopped at startup by a switch saved off.
//!
//! **What reaches the page is only what it draws**: progress in whole
//! percent, sent only when the view changes, because any wake of the page
//! repaints the whole window.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::StreamExt as _;

use super::fetch::{Models, States};
use super::models::{MODELS, Model, State};
use super::worker::{Event, Status, Transcriber};

/// What the transcriber should be doing.
#[derive(Debug, PartialEq, Eq)]
pub enum Want {
    Run(&'static Model),
    Off,
}

/// On with the chosen model while the switch is on and the model is on
/// disk; off otherwise, a download included.
pub fn want(on: bool, chosen: &'static Model, states: &States) -> Want {
    let ready = states.iter().any(|(id, state)| *id == chosen.id && *state == State::Ready);
    if on && ready { Want::Run(chosen) } else { Want::Off }
}

/// Whether the call screen offers a pause: while a model is loading or
/// loaded, which is while the switch is on with its model ready (or
/// `--transcribe` started one), and while paused.
pub fn pausable(status: &Status) -> bool {
    matches!(status, Status::Loading | Status::On | Status::Behind | Status::Paused)
}

/// What listeners are told, from the worker's own status and the pause.
pub fn under_pause(status: &Status, paused: bool) -> Status {
    if paused && pausable(status) { Status::Paused } else { status.clone() }
}

/// Whether a pause outlives the worker reaching `status`: not once nothing
/// runs. So the switch turned off (or a failure) clears it, and the next
/// turn-on starts unpaused.
pub fn stays_paused(paused: bool, status: &Status) -> bool {
    paused && pausable(status)
}

/// What to do about `want`, given what was last started (`None` once
/// stopped, or never started).
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Start(&'static Model),
    Stop,
    Nothing,
}

/// Starts only a model not already started, so a failed start is not
/// retried for ever, and a new choice restarts.
pub fn act(running: Option<&str>, want: Want) -> Act {
    match want {
        Want::Run(model) if running == Some(model.id) => Act::Nothing,
        Want::Run(model) => Act::Start(model),
        Want::Off if running.is_some() => Act::Stop,
        Want::Off => Act::Nothing,
    }
}

/// A model's state as the tab draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Absent,
    /// Whole percent: the page hears of a download a hundred times at most.
    Downloading(u8),
    Ready,
    Failed(String),
}

pub fn shown(state: &State) -> Shown {
    match state {
        State::Absent => Shown::Absent,
        State::Downloading { done, total } => Shown::Downloading((super::models::permille(*done, *total) / 10) as u8),
        State::Ready => Shown::Ready,
        State::Failed(reason) => Shown::Failed(reason.clone()),
    }
}

/// Everything the tab draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub on: bool,
    pub chosen: &'static Model,
    /// The table's models in its order, each with where it stands.
    pub models: Vec<(&'static Model, Shown)>,
    pub status: Status,
}

fn view(on: bool, chosen: &'static Model, states: &States, status: &Status) -> View {
    let models = MODELS
        .iter()
        .map(|model| {
            let state = states.iter().find(|(id, _)| *id == model.id).map(|(_, state)| shown(state));
            (model, state.unwrap_or(Shown::Absent))
        })
        .collect();
    View { on, chosen, models, status: status.clone() }
}

/// What `--transcribe` started, for [`Act`]: never a model id, so the first
/// touch of the switch replaces it.
const FLAG: &str = "--transcribe";

/// The switch, held for the whole run. One per process, beside the
/// transcriber it drives.
pub struct Transcription {
    transcriber: Arc<Transcriber>,
    models: Models,
    inner: Mutex<Inner>,
}

struct Inner {
    on: bool,
    chosen: &'static Model,
    states: States,
    status: Status,
    /// What was last started, or `None`.
    running: Option<&'static str>,
    /// While `--transcribe` has it, until the switch or the model is touched.
    held: bool,
    listeners: Vec<UnboundedSender<View>>,
    sent: Option<View>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Transcription {
    /// Starts following the models on disk and the transcriber's status,
    /// with the switch and model as saved. `flag`: `--transcribe` started
    /// the transcriber already.
    pub fn start(transcriber: Arc<Transcriber>, on: bool, chosen: &'static Model, flag: bool) -> Arc<Self> {
        let (states_tx, mut states_rx) = unbounded();
        let models = Models::start(states_tx);
        let this = Arc::new(Self {
            transcriber: transcriber.clone(),
            inner: Mutex::new(Inner {
                on,
                chosen,
                states: models.states(),
                status: transcriber.status(),
                running: flag.then_some(FLAG),
                held: flag,
                listeners: Vec::new(),
                sent: None,
            }),
            models,
        });
        let (events_tx, mut events) = unbounded();
        transcriber.listen(events_tx);
        let Some(runtime) = crate::net::runtime::runtime() else {
            tracing::warn!("[transcribe] no runtime; the switch will not follow downloads");
            return this;
        };
        let states = this.clone();
        runtime.spawn(async move {
            while let Some(next) = states_rx.next().await {
                let mut inner = lock(&states.inner);
                inner.states = next;
                states.reconcile(&mut inner);
                states.publish(&mut inner);
            }
        });
        let statuses = this.clone();
        runtime.spawn(async move {
            // Lines arrive here too, and are dropped unread: nothing said
            // goes further from this listener.
            while let Some(event) = events.next().await {
                if let Event::Status(status) = event {
                    let mut inner = lock(&statuses.inner);
                    inner.status = status;
                    statuses.publish(&mut inner);
                }
            }
        });
        {
            let mut inner = lock(&this.inner);
            this.reconcile(&mut inner);
        }
        this
    }

    /// Sends `listener` the view now, then each change of it until closed.
    pub fn watch(&self, listener: UnboundedSender<View>) {
        let mut inner = lock(&self.inner);
        let now = view(inner.on, inner.chosen, &inner.states, &inner.status);
        if listener.unbounded_send(now.clone()).is_ok() {
            inner.listeners.push(listener);
            inner.sent = Some(now);
        }
    }

    /// The switch, as a person sets it. Saved by the caller.
    pub fn set_on(&self, on: bool) {
        let mut inner = lock(&self.inner);
        inner.on = on;
        inner.held = false;
        tracing::info!("[transcribe] switch {}", if on { "on" } else { "off" });
        self.reconcile(&mut inner);
        self.publish(&mut inner);
    }

    /// The model to transcribe with; restarts the transcriber if it is on.
    pub fn set_model(&self, model: &'static Model) {
        let mut inner = lock(&self.inner);
        inner.chosen = model;
        inner.held = false;
        tracing::info!("[transcribe] model {}", model.id);
        self.reconcile(&mut inner);
        self.publish(&mut inner);
    }

    /// The confidence under which a short line is dropped (`doubt.rs`).
    pub fn floor(&self) -> f32 {
        self.transcriber.floor()
    }

    /// Sets it, from the next line on. Saved by the caller.
    pub fn set_floor(&self, floor: f32) {
        self.transcriber.set_floor(floor);
    }

    /// Pauses or resumes transcription, from the call screen. Not saved:
    /// it lasts until toggled, or until transcription stops.
    pub fn set_paused(&self, paused: bool) {
        self.transcriber.set_paused(paused);
    }

    /// Downloads a model; only ever from a click.
    pub fn fetch(&self, model: &'static Model) {
        self.models.fetch(model.id);
    }

    pub fn cancel(&self, model: &'static Model) {
        self.models.cancel(model.id);
    }

    /// Deletes a model's files, stopping the transcriber first if it has it.
    pub fn delete(&self, model: &'static Model) {
        let mut inner = lock(&self.inner);
        if inner.running == Some(model.id) {
            self.transcriber.stop();
            inner.running = None;
        }
        self.models.delete(model.id);
    }

    fn reconcile(&self, inner: &mut Inner) {
        if inner.held {
            return;
        }
        match act(inner.running, want(inner.on, inner.chosen, &inner.states)) {
            Act::Start(model) => {
                self.transcriber.start(model);
                inner.running = Some(model.id);
            }
            Act::Stop => {
                self.transcriber.stop();
                inner.running = None;
            }
            Act::Nothing => {}
        }
    }

    /// Tells listeners of a change in what they draw, and only then.
    fn publish(&self, inner: &mut Inner) {
        let now = view(inner.on, inner.chosen, &inner.states, &inner.status);
        if inner.sent.as_ref() == Some(&now) {
            return;
        }
        inner.listeners.retain(|listener| listener.unbounded_send(now.clone()).is_ok());
        inner.sent = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::models::default_model;

    fn other() -> &'static Model {
        MODELS.iter().find(|model| model.id != default_model().id).expect("two models")
    }

    fn states(chosen: State, other_state: State) -> States {
        vec![(default_model().id, chosen), (other().id, other_state)]
    }

    #[test]
    fn on_with_the_chosen_model_ready_only() {
        let chosen = default_model();
        assert_eq!(want(true, chosen, &states(State::Ready, State::Absent)), Want::Run(chosen));
        assert_eq!(want(false, chosen, &states(State::Ready, State::Ready)), Want::Off);
        // Another model being ready is not the chosen one being ready.
        assert_eq!(want(true, chosen, &states(State::Absent, State::Ready)), Want::Off);
        assert_eq!(want(true, chosen, &states(State::Downloading { done: 1, total: 2 }, State::Absent)), Want::Off);
        assert_eq!(want(true, chosen, &states(State::Failed("No network".into()), State::Absent)), Want::Off);
        assert_eq!(want(true, chosen, &Vec::new()), Want::Off);
    }

    #[test]
    fn starts_once_restarts_on_a_new_model_and_stops_once() {
        let first = default_model();
        assert_eq!(act(None, Want::Run(first)), Act::Start(first));
        // Already started, even if it then failed: no retry until touched.
        assert_eq!(act(Some(first.id), Want::Run(first)), Act::Nothing);
        assert_eq!(act(Some(first.id), Want::Run(other())), Act::Start(other()));
        assert_eq!(act(Some(first.id), Want::Off), Act::Stop);
        assert_eq!(act(None, Want::Off), Act::Nothing);
        // What the flag started gives way to the switch either way.
        assert_eq!(act(Some(FLAG), Want::Run(first)), Act::Start(first));
        assert_eq!(act(Some(FLAG), Want::Off), Act::Stop);
    }

    #[test]
    fn paused_under_a_running_model_feeds_nothing_and_is_not_transcribing() {
        use crate::transcribe::worker::listening;
        for running in [Status::Loading, Status::On, Status::Behind] {
            assert_eq!(under_pause(&running, true), Status::Paused);
            assert!(!listening(&under_pause(&running, true)), "paused is not transcribing");
            // Unpaused, it runs again as it was.
            assert_eq!(under_pause(&running, false), running);
            assert!(listening(&under_pause(&running, false)));
            assert!(pausable(&running));
            assert!(stays_paused(true, &running));
        }
        assert!(pausable(&Status::Paused));
    }

    #[test]
    fn nothing_running_hides_the_pause_and_clears_it() {
        for stopped in [Status::Off, Status::Failed("no model".into())] {
            assert!(!pausable(&stopped), "no control shown");
            assert!(!stays_paused(true, &stopped), "the pause is cleared");
            assert_eq!(under_pause(&stopped, true), stopped);
        }
        assert!(!stays_paused(false, &Status::On));
    }

    #[test]
    fn progress_is_drawn_in_whole_percent() {
        let total = 729_574_912;
        assert_eq!(shown(&State::Downloading { done: 0, total }), Shown::Downloading(0));
        assert_eq!(shown(&State::Downloading { done: total / 100 - 1, total }), Shown::Downloading(0));
        assert_eq!(shown(&State::Downloading { done: total * 42 / 100 + 5, total }), Shown::Downloading(42));
        assert_eq!(shown(&State::Downloading { done: total, total }), Shown::Downloading(100));
        assert_eq!(shown(&State::Downloading { done: 5, total: 0 }), Shown::Downloading(0));
    }

    /// Bytes arriving within one percent make the same view, which is never
    /// sent twice: the page is not woken for them.
    #[test]
    fn bytes_within_a_percent_make_no_new_view() {
        let total = 200_000_000;
        let a = view(true, default_model(), &states(State::Downloading { done: 10_000_000, total }, State::Absent), &Status::Off);
        let b = view(true, default_model(), &states(State::Downloading { done: 11_900_000, total }, State::Absent), &Status::Off);
        let c = view(true, default_model(), &states(State::Downloading { done: 12_000_000, total }, State::Absent), &Status::Off);
        assert_eq!(a, b);
        assert_ne!(b, c);
    }

    #[test]
    fn the_view_lists_every_model_in_the_tables_order() {
        let drawn = view(false, other(), &vec![(other().id, State::Ready)], &Status::Off);
        let ids: Vec<&str> = drawn.models.iter().map(|(model, _)| model.id).collect();
        let table: Vec<&str> = MODELS.iter().map(|model| model.id).collect();
        assert_eq!(ids, table);
        assert_eq!(drawn.models.iter().find(|(model, _)| model.id == other().id).map(|(_, shown)| shown), Some(&Shown::Ready));
        assert_eq!(drawn.models.iter().find(|(model, _)| model.id == default_model().id).map(|(_, shown)| shown), Some(&Shown::Absent));
    }
}
