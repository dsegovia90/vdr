//! The transcriber: one worker thread, one loaded model, every person's
//! segments in one queue, lines out.
//!
//! **One thread and one model** because a model is a few hundred megabytes
//! and the measurements found one fast enough for a room taking turns
//! (25 times real time on the processor, 100 on the graphics chip, one
//! stream). How it falls behind, and what it drops then, is `queue`'s.
//!
//! **Loaded when turned on, freed when turned off.** [`Transcriber::start`]
//! starts a worker that loads the model and then works; [`Transcriber::stop`]
//! closes the taps and the worker ends within [`LOOK`] or as its current
//! segment finishes, and drops the model as it goes. A start while an old
//! worker is still finishing waits for it on the new worker's thread, so two
//! models are never loaded at once and nobody's thread waits.
//!
//! **A pause keeps the model** ([`Transcriber::set_paused`]): the taps are
//! fed nothing and the status says `Paused`, so a resume is immediate. It is
//! cleared whenever nothing runs, so the switch turned off and on again
//! starts unpaused.
//!
//! **Each turn-on is a generation.** What an older one transcribes after a
//! stop or a restart is discarded, and every status and line is sent only
//! while its generation is the current one, checked under the same lock the
//! switch takes.
//!
//! **Our own name is read as the worker takes our segment**, not as it was
//! cut, because our microphone's tap runs on the capture driver's thread,
//! which must not wait on a lock. A peer's name is read as their segment is
//! cut. Our id is the endpoint's, empty before the call has bound one.
//!
//! **Lines are not strictly in the order things were said**: the queue takes
//! the oldest waiting first, but a long turn reaches it only when it ends,
//! after a shorter reply that started later has been written. Each line
//! carries when it was said, to sort by.
//!
//! **A short lone word is a line unless the model itself doubted it.** The
//! model can write "Yeah." or "Okay." for a cough or a key, and a real
//! one-word answer reads the same, so nothing is dropped for what it says:
//! only a word or two from under two seconds of audio that the model was
//! unsure of (`doubt.rs`, with the measurements). Those are counted.
//!
//! **Posts from programs pass through here too** ([`Transcriber::post`]):
//! text a program on this computer handed back over the tool socket
//! (`crate::tools`), shown only to us. They go to the same listeners as
//! lines, so the panel, the transcript file and the socket's followers see
//! lines and posts in one order. The transcriber does nothing else with
//! them: they never reach the taps, the model or the call.
//!
//! **Nothing said is ever logged**: counts, lengths and timings only. A
//! [`Line`]'s `Debug` leaves its text out, and a [`Post`]'s its text and its
//! tool's name.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use futures_channel::mpsc::UnboundedSender;

use super::doubt;
use super::engine::{Engine, EngineError};
use super::feed::{Feed, Piece, Speaker};
use super::models::Model;
use super::queue::Queue;
use crate::net::PeerStats;

/// The most audio that waits for the model before the oldest is dropped.
///
/// At the measured 25 times real time on the processor, this much drains in
/// about five seconds, so reaching it means the machine is slower than real
/// time for a while, not that a burst came in (inferred from the spike's
/// speeds, not measured in a call). About 7.7 MB of samples.
pub const BACKLOG: Duration = Duration::from_secs(120);

/// Segments that can wait on the way in while the model is busy with one.
/// Each is at most 15 s, so at most about 16 MB.
const INTAKE: usize = 16;

/// How often an idle worker looks whether it has been turned off.
const LOOK: Duration = Duration::from_millis(250);

/// What turns samples into text: the engine, or a stand-in in tests.
pub trait Recognise {
    /// The text in `samples` (16 kHz mono), trimmed; empty for nothing.
    fn transcribe(&mut self, samples: &[f32]) -> Result<String, EngineError>;

    /// The text, and how sure the model was of its least sure token (0 to
    /// 1), for one that says.
    fn transcribe_scored(&mut self, samples: &[f32]) -> Result<(String, Option<f32>), EngineError> {
        self.transcribe(samples).map(|text| (text, None))
    }
}

impl Recognise for Engine {
    fn transcribe(&mut self, samples: &[f32]) -> Result<String, EngineError> {
        Engine::transcribe(self, samples)
    }

    fn transcribe_scored(&mut self, samples: &[f32]) -> Result<(String, Option<f32>), EngineError> {
        Engine::transcribe_scored(self, samples)
    }
}

/// Loads the model on the worker's thread; the error is fit to show.
type Loader = Box<dyn FnOnce() -> Result<Box<dyn Recognise>, String> + Send>;

/// What the transcriber is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    /// Turned on; the model is loading.
    Loading,
    On,
    /// On, but dropping the oldest waiting speech, until it catches up.
    Behind,
    /// On with the model loaded, fed nothing until resumed. Never the
    /// worker's own: what a pause makes of `Loading`, `On` or `Behind`.
    Paused,
    /// Turned on and could not start, with why, fit to show.
    Failed(String),
}

/// One thing someone said.
#[derive(Clone, PartialEq, Eq)]
pub struct Line {
    /// When its first sample was heard, by this machine's clock.
    pub started: SystemTime,
    /// How long the segment was.
    pub length: Duration,
    /// The speaker's endpoint id; for our own lines, ours, empty before
    /// the call bound one.
    pub id: String,
    /// Whether we said it.
    pub own: bool,
    /// Their name as shown then, cleaned; `None` for no name.
    pub name: Option<String>,
    pub text: String,
}

impl std::fmt::Debug for Line {
    /// Never the text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Line")
            .field("started", &self.started)
            .field("length", &self.length)
            .field("id", &crate::name::short(&self.id))
            .field("own", &self.own)
            .finish_non_exhaustive()
    }
}

/// Text a program on this computer posted, shown only to us.
#[derive(Clone, PartialEq, Eq)]
pub struct Post {
    /// When it arrived, by this machine's clock.
    pub at: SystemTime,
    /// The name the program gave, cleaned (`name::clean`); `None` for none.
    pub tool: Option<String>,
    /// Cleaned: no control characters but newlines (`tools::wire::clean_text`).
    pub text: String,
}

impl std::fmt::Debug for Post {
    /// Never the text, nor the tool's name: its length only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Post")
            .field("at", &self.at)
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// What a listener hears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Sent when it changes, and once to each new listener.
    Status(Status),
    Line(Line),
    /// A program's post, whatever the status: it is not speech.
    Post(Post),
}

/// What the current turn-on has done, for the log and the interface. Counts
/// only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Lines sent.
    pub lines: u64,
    /// Segments the model found nothing in.
    pub empty: u64,
    /// Segments the model failed on.
    pub failed: u64,
    /// Short lines dropped because the model doubted them.
    pub doubted: u64,
    /// Segments dropped unheard while behind.
    pub dropped: u64,
}

/// The generation and the status, under one lock.
#[derive(Debug)]
struct State {
    /// The current generation, zero while off.
    generation: u64,
    /// The worker's own status.
    status: Status,
    /// Paused from the call screen; cleared whenever nothing runs.
    paused: bool,
    /// What listeners were last told: `status` under the pause.
    shown: Status,
}

/// The handle: turns transcription on and off, and tells whoever listens.
/// One per process; `Send + Sync`.
pub struct Transcriber {
    shared: Arc<Shared>,
    /// The last generation handed out, and the worker that has it or had
    /// it last. Taken before `shared.state`, never after.
    control: Mutex<(u64, Option<JoinHandle<()>>)>,
}

struct Shared {
    feed: Arc<Feed>,
    /// Ourselves, for our own name.
    local: Arc<PeerStats>,
    /// The current generation (zero while off) and the status. One lock,
    /// so a check of the generation and what is sent on it are one step.
    state: Mutex<State>,
    listeners: Mutex<Vec<UnboundedSender<Event>>>,
    counts: Mutex<Counts>,
    /// Bumped once per worker that ends, for tests to wait on.
    ended: AtomicU64,
    /// The confidence under which a short line is dropped (`doubt.rs`), as
    /// an `f32`'s bits: the dial sets it while the worker runs.
    floor: AtomicU32,
}

impl Transcriber {
    /// The confidence under which a short line is dropped; from the next
    /// line on.
    pub fn set_floor(&self, floor: f32) {
        self.shared.floor.store(doubt::clean(floor).to_bits(), Ordering::Relaxed);
    }

    pub fn floor(&self) -> f32 {
        f32::from_bits(self.shared.floor.load(Ordering::Relaxed))
    }

    /// Off until started. `feed` is the taps' (`Controls::transcript_feed`),
    /// `local` our own entry, for our name.
    pub fn new(feed: Arc<Feed>, local: Arc<PeerStats>) -> Self {
        Self {
            shared: Arc::new(Shared {
                feed,
                local,
                state: Mutex::new(State { generation: 0, status: Status::Off, paused: false, shown: Status::Off }),
                listeners: Mutex::new(Vec::new()),
                counts: Mutex::new(Counts::default()),
                ended: AtomicU64::new(0),
                floor: AtomicU32::new(doubt::FLOOR.to_bits()),
            }),
            control: Mutex::new((0, None)),
        }
    }

    /// Turns transcription on with `model`, which must be downloaded
    /// already; if it is not, the status says so.
    pub fn start(&self, model: &'static Model) {
        let dir = super::fetch::models_dir();
        match super::fetch::on_disk(model, dir.as_deref()) {
            super::models::State::Ready => {
                let path = dir.expect("ready means there is a folder").join(model.final_name());
                self.start_file(path);
            }
            _ => {
                tracing::warn!("[transcribe] {} is not downloaded; transcription stays off", model.id);
                self.fail(format!("{} is not downloaded", model.name));
            }
        }
    }

    /// Turns transcription on with the model file at `path`.
    pub fn start_file(&self, path: PathBuf) {
        self.start_with(Box::new(move || {
            let engine = Engine::load(&path).map_err(|error| error.to_string())?;
            // Only here, where the real engine is loaded for the app: a
            // test's stand-in must not make the test process exit clean.
            super::engine::end_at_exit();
            Ok(Box::new(engine) as Box<dyn Recognise>)
        }));
    }

    /// Turns transcription on as `--transcribe <value>` asks: a model id
    /// from the table, already downloaded, or a path to a model file (for a
    /// test run whose data folder has none).
    pub fn start_from_flag(&self, value: &str) {
        match choose(value) {
            Ok(Choice::Model(model)) => self.start(model),
            Ok(Choice::File(path)) => self.start_file(path),
            Err(error) => {
                tracing::error!("--transcribe {error}");
                self.fail(error);
            }
        }
    }

    fn start_with(&self, load: Loader) {
        let Ok(mut control) = self.control.lock() else { return };
        control.0 += 1;
        let generation = control.0;
        if let Ok(mut counts) = self.shared.counts.lock() {
            *counts = Counts::default();
        }
        self.shared.switch(generation, Status::Loading);
        let previous = control.1.take();
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new().name("transcriber".into()).spawn(move || {
            if let Some(previous) = previous {
                let _ = previous.join();
            }
            work(&shared, generation, load);
            shared.ended.fetch_add(1, Ordering::Relaxed);
        });
        match spawned {
            Ok(handle) => control.1 = Some(handle),
            Err(error) => {
                tracing::warn!("[transcribe] could not start the worker: {error}");
                self.shared.switch(0, Status::Failed("could not start transcription".to_string()));
            }
        }
    }

    /// Turns transcription off. The model is freed as the worker ends,
    /// within a quarter of a second or as its current segment finishes.
    pub fn stop(&self) {
        let Ok(_control) = self.control.lock() else { return };
        self.shared.switch(0, Status::Off);
    }

    /// Off, with a reason that shows.
    fn fail(&self, reason: String) {
        let Ok(_control) = self.control.lock() else { return };
        self.shared.switch(0, Status::Failed(reason));
    }

    /// Pauses or resumes: paused, the model stays loaded and nothing is fed
    /// to it (`Feed::set_paused`), and the status says `Paused`. Only while
    /// something runs; a stop clears it.
    pub fn set_paused(&self, paused: bool) {
        let Ok(mut state) = self.shared.state.lock() else { return };
        if state.paused == paused || (paused && !super::switch::pausable(&state.status)) {
            return;
        }
        tracing::info!("[transcribe] {}", if paused { "paused" } else { "resumed" });
        state.paused = paused;
        self.shared.show(&mut state);
    }

    /// What listeners are told: the worker's status under the pause.
    pub fn status(&self) -> Status {
        self.shared.state.lock().map(|state| state.shown.clone()).unwrap_or(Status::Off)
    }

    /// What the current (or last) turn-on has done.
    pub fn counts(&self) -> Counts {
        self.shared.counts.lock().map(|counts| *counts).unwrap_or_default()
    }

    /// Hands a program's post to every listener, on or off. Never to the
    /// taps, the model or the call.
    pub fn post(&self, post: Post) {
        self.shared.emit(Event::Post(post));
    }

    /// Sends `listener` the status now, then every change, every line and
    /// every post until it is closed. Lines said before it listened are not
    /// sent.
    pub fn listen(&self, listener: UnboundedSender<Event>) {
        let Ok(state) = self.shared.state.lock() else { return };
        if listener.unbounded_send(Event::Status(state.shown.clone())).is_err() {
            return;
        }
        if let Ok(mut listeners) = self.shared.listeners.lock() {
            listeners.push(listener);
        }
    }
}

/// What `--transcribe` names.
#[derive(Debug, PartialEq)]
enum Choice {
    Model(&'static Model),
    /// A model file.
    File(PathBuf),
}

fn choose(value: &str) -> Result<Choice, String> {
    if let Some(model) = super::models::by_id(value) {
        return Ok(Choice::Model(model));
    }
    let path = PathBuf::from(value);
    if path.extension().is_none_or(|extension| extension != "gguf") {
        let ids: Vec<&str> = super::models::MODELS.iter().map(|model| model.id).collect();
        return Err(format!("is neither a model ({}) nor a .gguf file", ids.join(", ")));
    }
    Ok(Choice::File(path))
}

impl Shared {
    /// Makes `generation` the current one with `status`, and turns the taps
    /// off; the worker opens them again once its model is loading.
    fn switch(&self, generation: u64, status: Status) {
        let Ok(mut state) = self.state.lock() else { return };
        state.generation = generation;
        self.feed.close();
        self.set(&mut state, status);
    }

    /// Runs `then` with the state held if `generation` is still current.
    fn current<R>(&self, generation: u64, then: impl FnOnce(&mut State) -> R) -> Option<R> {
        let mut state = self.state.lock().ok()?;
        (state.generation == generation).then(|| then(&mut state))
    }

    /// Sets the worker's status, telling listeners only of a change.
    fn set(&self, state: &mut State, status: Status) {
        state.status = status;
        self.show(state);
    }

    /// Applies the pause to the taps and to what is shown, and tells
    /// listeners of a change.
    ///
    /// Our own entry says whether we transcribe, for presence and our tile:
    /// from the moment we start loading, since what is said meanwhile waits
    /// to be transcribed; not after a failure, which transcribes nothing;
    /// and not while paused, which feeds nothing.
    fn show(&self, state: &mut State) {
        state.paused = super::switch::stays_paused(state.paused, &state.status);
        self.feed.set_paused(state.paused);
        let shown = super::switch::under_pause(&state.status, state.paused);
        self.local.set_transcribing(listening(&shown));
        if state.shown != shown {
            state.shown = shown.clone();
            self.emit(Event::Status(shown));
        }
    }

    /// Sends to every listener, forgetting the ones that have gone.
    fn emit(&self, event: Event) {
        if let Ok(mut listeners) = self.listeners.lock() {
            listeners.retain(|listener| listener.unbounded_send(event.clone()).is_ok());
        }
    }

    fn count(&self, what: impl FnOnce(&mut Counts)) {
        if let Ok(mut counts) = self.counts.lock() {
            what(&mut counts);
        }
    }
}

/// Whether `status` means what is said is being, or about to be, written
/// down: what the room is told, and our tile shows. Not while paused.
pub fn listening(status: &Status) -> bool {
    matches!(status, Status::Loading | Status::On | Status::Behind)
}

/// One turn-on, start to end, on the worker's thread.
fn work(shared: &Shared, generation: u64, load: Loader) {
    let (sender, intake) = sync_channel(INTAKE);
    // Opened before the model loads, so what is said while it loads waits
    // in the intake rather than being lost.
    if shared.current(generation, |_| shared.feed.open(generation, sender)).is_none() {
        return;
    }
    let engine = match load() {
        Ok(engine) => engine,
        Err(reason) => {
            tracing::warn!("[transcribe] could not start: {reason}");
            shared.current(generation, |state| {
                shared.feed.close();
                state.generation = 0;
                shared.set(state, Status::Failed(reason));
            });
            return;
        }
    };
    if shared.current(generation, |state| shared.set(state, Status::On)).is_none() {
        return;
    }
    tracing::info!("[transcribe] on");
    run(shared, generation, &intake, engine);
    let counts = shared.counts.lock().map(|counts| *counts).unwrap_or_default();
    tracing::info!(
        "[transcribe] off: {} lines, {} empty, {} failed, {} doubted, {} dropped while behind; model freed",
        counts.lines,
        counts.empty,
        counts.failed,
        counts.doubted,
        counts.dropped
    );
}

/// Takes segments oldest first and sends a line for each that says
/// something, until turned off. The engine is dropped on the way out.
fn run(shared: &Shared, generation: u64, intake: &Receiver<Piece>, mut engine: Box<dyn Recognise>) {
    let mut queue: Queue<Piece> = Queue::new(BACKLOG);
    let mut behind = false;
    let push = |queue: &mut Queue<Piece>, piece: Piece| queue.push(piece.segment.started, piece.segment.length, piece);
    loop {
        if shared.current(generation, |_| ()).is_none() {
            return;
        }
        if queue.is_empty() {
            match intake.recv_timeout(LOOK) {
                Ok(piece) => push(&mut queue, piece),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        while let Ok(piece) = intake.try_recv() {
            push(&mut queue, piece);
        }
        let (missed, audio) = shared.feed.take_missed();
        queue.missed(missed, audio);
        if !behind && queue.behind().is_some() {
            behind = true;
            tracing::warn!(
                "[transcribe] behind: dropping the oldest waiting speech ({} segments, {:.1} s waiting)",
                queue.len(),
                queue.audio().as_secs_f32()
            );
            shared.current(generation, |state| shared.set(state, Status::Behind));
        }
        if let Some(piece) = queue.pop() {
            let said = engine.transcribe_scored(&piece.segment.samples);
            if shared.current(generation, |_| ()).is_none() {
                return;
            }
            heard(shared, generation, piece, said);
        }
        if let Some(cost) = queue.caught_up() {
            behind = false;
            shared.count(|counts| counts.dropped += cost.segments);
            tracing::info!(
                "[transcribe] caught up, after dropping {} segments ({:.1} s of audio)",
                cost.segments,
                cost.audio.as_secs_f32()
            );
            shared.current(generation, |state| shared.set(state, Status::On));
        }
    }
}

/// What became of one segment: a line, or a count.
fn heard(shared: &Shared, generation: u64, piece: Piece, said: Result<(String, Option<f32>), EngineError>) {
    let Piece { speaker, segment } = piece;
    let text = match said {
        Ok((text, _)) if text.is_empty() => return shared.count(|counts| counts.empty += 1),
        Ok((text, confidence)) => {
            // The confidence is a number about the model, not anything said.
            if doubt::short(&text, segment.length) {
                let floor = f32::from_bits(shared.floor.load(Ordering::Relaxed));
                let dropped = doubt::doubtful(&text, segment.length, confidence, floor);
                tracing::debug!(
                    "[transcribe] a short line ({:.1} s), confidence {} against {floor:.2}: {}",
                    segment.length.as_secs_f32(),
                    confidence.map_or("none".to_string(), |confidence| format!("{confidence:.2}")),
                    if dropped { "dropped as doubtful" } else { "kept" }
                );
                if dropped {
                    return shared.count(|counts| counts.doubted += 1);
                }
            }
            text
        }
        Err(error) => {
            tracing::warn!("[transcribe] {:.1} s of audio not transcribed: {error}", segment.length.as_secs_f32());
            return shared.count(|counts| counts.failed += 1);
        }
    };
    let (id, own, name) = match speaker {
        Speaker::Me => (shared.feed.me().unwrap_or_default(), true, shared.local.name()),
        Speaker::Peer { id, name } => (id, false, name),
    };
    let line = Line {
        started: segment.started,
        length: segment.length,
        name: name.as_deref().and_then(crate::name::clean),
        id,
        own,
        text,
    };
    let waited = SystemTime::now()
        .duration_since(segment.started + segment.length)
        .unwrap_or_default();
    tracing::debug!(
        "[transcribe] a line from {} ({:.1} s, {} ms after it ended)",
        if own { "us".to_string() } else { crate::name::short(&line.id) },
        segment.length.as_secs_f32(),
        waited.as_millis()
    );
    shared.current(generation, |_| {
        shared.count(|counts| counts.lines += 1);
        shared.emit(Event::Line(line));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::segment::Segment;
    use futures_channel::mpsc::{unbounded, UnboundedReceiver};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::{Sender, channel};
    use std::time::Instant;

    /// Says `texts[k]` for a segment whose first sample is `k`; waits for
    /// a go on `gate` first when it has one; marks `dropped` when freed.
    struct Fake {
        texts: Vec<&'static str>,
        gate: Option<Receiver<()>>,
        dropped: Arc<AtomicBool>,
    }

    impl Recognise for Fake {
        fn transcribe(&mut self, samples: &[f32]) -> Result<String, EngineError> {
            if let Some(gate) = &self.gate {
                let _ = gate.recv_timeout(Duration::from_secs(10));
            }
            let text = self.texts[samples[0] as usize];
            Ok(text.split_once('|').map_or(text, |(_, text)| text).to_string())
        }

        /// A text written `0.50|Yeah.` comes with that confidence.
        fn transcribe_scored(&mut self, samples: &[f32]) -> Result<(String, Option<f32>), EngineError> {
            let confidence = self.texts[samples[0] as usize].split_once('|').and_then(|(score, _)| score.parse().ok());
            self.transcribe(samples).map(|text| (text, confidence))
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    struct Rig {
        transcriber: Transcriber,
        feed: Arc<Feed>,
        local: Arc<PeerStats>,
        events: UnboundedReceiver<Event>,
    }

    fn rig() -> Rig {
        let feed = Arc::new(Feed::default());
        let local = Arc::new(PeerStats::default());
        let transcriber = Transcriber::new(feed.clone(), local.clone());
        let (tx, events) = unbounded();
        transcriber.listen(tx);
        Rig { transcriber, feed, local, events }
    }

    fn fake(texts: &[&'static str]) -> (Loader, Arc<AtomicBool>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let engine = Fake { texts: texts.to_vec(), gate: None, dropped: dropped.clone() };
        (Box::new(move || Ok(Box::new(engine) as Box<dyn Recognise>)), dropped)
    }

    fn gated(texts: &[&'static str]) -> (Loader, Arc<AtomicBool>, Sender<()>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let (go, gate) = channel();
        let engine = Fake { texts: texts.to_vec(), gate: Some(gate), dropped: dropped.clone() };
        (Box::new(move || Ok(Box::new(engine) as Box<dyn Recognise>)), dropped, go)
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn next(events: &mut UnboundedReceiver<Event>) -> Event {
        let mut got = None;
        until("an event", || {
            got = events.try_recv().ok();
            got.is_some()
        });
        got.unwrap()
    }

    /// Everything sent so far, once nothing more arrives for a moment.
    fn settled(events: &mut UnboundedReceiver<Event>) -> Vec<Event> {
        let mut out = Vec::new();
        let mut quiet_since = Instant::now();
        while quiet_since.elapsed() < Duration::from_millis(400) {
            match events.try_recv() {
                Ok(event) => {
                    out.push(event);
                    quiet_since = Instant::now();
                }
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        out
    }

    fn at(secs: f64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000) + Duration::from_secs_f64(secs)
    }

    /// A made-up segment the fake reads as `texts[k]`.
    fn piece(speaker: Speaker, k: usize, started: f64, length: f64) -> Piece {
        Piece {
            speaker,
            segment: Segment { started: at(started), length: Duration::from_secs_f64(length), samples: vec![k as f32; 16] },
        }
    }

    fn ada() -> Speaker {
        Speaker::Peer { id: "a".repeat(64), name: Some("Ada".to_string()) }
    }

    /// Sends into the feed as a tap would, once the worker has opened it.
    fn say(feed: &Feed, piece: Piece) {
        until("the feed to open", || feed.generation() != 0);
        feed.sender(feed.generation()).expect("open").send(piece).unwrap();
    }

    fn line(event: Event) -> Line {
        match event {
            Event::Line(line) => line,
            other => panic!("expected a line, got {other:?}"),
        }
    }

    #[test]
    fn on_then_lines_with_who_said_them() {
        let mut rig = rig();
        assert_eq!(next(&mut rig.events), Event::Status(Status::Off));
        let (load, _) = fake(&["Shall we start?", "Yes."]);
        rig.transcriber.start_with(load);
        assert_eq!(next(&mut rig.events), Event::Status(Status::Loading));
        assert_eq!(next(&mut rig.events), Event::Status(Status::On));
        say(&rig.feed, piece(ada(), 0, 1.0, 2.0));
        let first = line(next(&mut rig.events));
        assert_eq!(first.text, "Shall we start?");
        assert_eq!((first.id.as_str(), first.own, first.name.as_deref()), ("a".repeat(64).as_str(), false, Some("Ada")));
        assert_eq!((first.started, first.length), (at(1.0), Duration::from_secs(2)));
        assert_eq!(rig.transcriber.counts().lines, 1);
        assert_eq!(rig.transcriber.status(), Status::On);
    }

    /// A pause keeps the model, feeds it nothing, and tells the room and
    /// our tile we are not transcribing; a resume is on again at once. A
    /// stop clears it, so the next turn-on starts unpaused.
    #[test]
    fn a_pause_keeps_the_model_and_says_we_are_not_transcribing() {
        let mut rig = rig();
        let (load, dropped) = fake(&["Back again."]);
        // Nothing runs: nothing to pause.
        rig.transcriber.set_paused(true);
        assert_eq!(rig.transcriber.status(), Status::Off);
        rig.transcriber.start_with(load);
        until("on", || rig.transcriber.status() == Status::On);
        assert!(rig.local.transcribing());
        rig.transcriber.set_paused(true);
        assert_eq!(rig.transcriber.status(), Status::Paused);
        assert_eq!(rig.feed.generation(), 0, "nothing is fed");
        assert!(!rig.local.transcribing(), "the room and our tile are told");
        std::thread::sleep(LOOK * 2);
        assert!(!dropped.load(Ordering::SeqCst), "the model stays loaded");
        rig.transcriber.set_paused(false);
        assert_eq!(rig.transcriber.status(), Status::On);
        assert!(rig.local.transcribing());
        say(&rig.feed, piece(ada(), 0, 1.0, 1.0));
        let events = settled(&mut rig.events);
        let statuses: Vec<&Event> = events.iter().filter(|event| matches!(event, Event::Status(_))).collect();
        assert_eq!(
            statuses,
            [&Event::Status(Status::Off), &Event::Status(Status::Loading), &Event::Status(Status::On), &Event::Status(Status::Paused), &Event::Status(Status::On)]
        );
        assert!(events.iter().any(|event| matches!(event, Event::Line(line) if line.text == "Back again.")));
        rig.transcriber.set_paused(true);
        rig.transcriber.stop();
        assert_eq!(rig.transcriber.status(), Status::Off);
        let (load, _) = fake(&[]);
        rig.transcriber.start_with(load);
        until("on again", || rig.transcriber.status() == Status::On);
        assert_ne!(rig.feed.generation(), 0, "a stop cleared the pause");
    }

    /// Ours carry our id and our name as they are when the worker takes
    /// the segment.
    #[test]
    fn our_own_lines_are_ours() {
        let mut rig = rig();
        let (load, _) = fake(&["Hello there."]);
        rig.feed.set_me("b".repeat(64));
        rig.local.set_name(Some("Bo".to_string()));
        rig.transcriber.start_with(load);
        say(&rig.feed, piece(Speaker::Me, 0, 0.0, 1.5));
        let ours = settled(&mut rig.events).into_iter().find_map(|event| match event {
            Event::Line(line) => Some(line),
            _ => None,
        });
        let ours = ours.expect("a line");
        assert_eq!((ours.id, ours.own, ours.name), ("b".repeat(64), true, Some("Bo".to_string())));
    }

    /// A short lone word is kept, however much it looks like a cough the
    /// model wrote down; empty text makes no line and is counted.
    #[test]
    fn a_short_lone_word_is_still_a_line_and_empty_text_is_not() {
        let mut rig = rig();
        let (load, _) = fake(&["Yeah.", "", "Yeah, right."]);
        rig.transcriber.start_with(load);
        say(&rig.feed, piece(ada(), 0, 0.0, 0.9));
        say(&rig.feed, piece(ada(), 1, 1.0, 0.9));
        say(&rig.feed, piece(ada(), 2, 4.0, 0.9));
        let lines: Vec<String> = settled(&mut rig.events)
            .into_iter()
            .filter_map(|event| match event {
                Event::Line(line) => Some(line.text),
                _ => None,
            })
            .collect();
        assert_eq!(lines, ["Yeah.", "Yeah, right."]);
        let counts = rig.transcriber.counts();
        assert_eq!((counts.lines, counts.empty), (2, 1));
    }

    #[test]
    fn a_short_word_the_model_doubted_is_counted_not_sent() {
        let mut rig = rig();
        let (load, _) = fake(&["0.55|Yeah.", "0.90|No.", "0.30|It was the SSO thing."]);
        rig.transcriber.start_with(load);
        say(&rig.feed, piece(ada(), 0, 0.0, 0.9));
        say(&rig.feed, piece(ada(), 1, 1.0, 0.9));
        say(&rig.feed, piece(ada(), 2, 4.0, 1.5));
        let lines: Vec<String> = settled(&mut rig.events)
            .into_iter()
            .filter_map(|event| match event {
                Event::Line(line) => Some(line.text),
                _ => None,
            })
            .collect();
        // A sentence is kept however unsure the model was of a word in it.
        assert_eq!(lines, ["No.", "It was the SSO thing."]);
        let counts = rig.transcriber.counts();
        assert_eq!((counts.lines, counts.doubted), (2, 1));
    }

    #[test]
    fn a_model_that_will_not_load_says_why_and_leaves_the_taps_off() {
        let mut rig = rig();
        rig.transcriber.start_with(Box::new(|| Err("the speech model could not be loaded".to_string())));
        let events = settled(&mut rig.events);
        assert_eq!(
            events,
            [
                Event::Status(Status::Off),
                Event::Status(Status::Loading),
                Event::Status(Status::Failed("the speech model could not be loaded".to_string()))
            ]
        );
        assert_eq!(rig.feed.generation(), 0);
    }

    /// The room is told from the start of loading until off, and not
    /// after a model that would not load.
    #[test]
    fn our_entry_says_we_transcribe_while_loading_and_on_only() {
        let rig = rig();
        assert!(!rig.local.transcribing());
        let (load, _, go) = gated(&[]);
        rig.transcriber.start_with(load);
        assert!(rig.local.transcribing(), "loading counts");
        until("on", || rig.transcriber.status() == Status::On);
        assert!(rig.local.transcribing());
        rig.transcriber.stop();
        drop(go);
        assert!(!rig.local.transcribing());
        rig.transcriber.start_with(Box::new(|| Err("this processor is too old for transcription".to_string())));
        until("failed", || matches!(rig.transcriber.status(), Status::Failed(_)));
        assert!(!rig.local.transcribing());
    }

    #[test]
    fn off_frees_the_model_and_closes_the_taps() {
        let mut rig = rig();
        let (load, dropped) = fake(&[]);
        rig.transcriber.start_with(load);
        until("on", || rig.transcriber.status() == Status::On);
        rig.transcriber.stop();
        assert_eq!(rig.feed.generation(), 0);
        until("the model to be freed", || dropped.load(Ordering::SeqCst));
        let statuses = settled(&mut rig.events);
        assert_eq!(statuses.last(), Some(&Event::Status(Status::Off)));
    }

    /// What was being transcribed when the switch went off never appears.
    #[test]
    fn a_line_finished_after_off_is_discarded() {
        let mut rig = rig();
        let (load, dropped, go) = gated(&["Secret."]);
        rig.transcriber.start_with(load);
        say(&rig.feed, piece(ada(), 0, 0.0, 2.0));
        until("on", || rig.transcriber.status() == Status::On);
        std::thread::sleep(Duration::from_millis(50));
        rig.transcriber.stop();
        go.send(()).unwrap();
        until("the model to be freed", || dropped.load(Ordering::SeqCst));
        assert!(!settled(&mut rig.events).iter().any(|event| matches!(event, Event::Line(_))));
        assert_eq!(rig.transcriber.counts().lines, 0);
    }

    /// A turn-on waits for the last one's worker, so two models are never
    /// held at once.
    #[test]
    fn on_again_frees_the_old_model_before_loading_the_new() {
        let rig = rig();
        let (load, first_dropped, go) = gated(&["One."]);
        rig.transcriber.start_with(load);
        say(&rig.feed, piece(ada(), 0, 0.0, 2.0));
        until("on", || rig.transcriber.status() == Status::On);
        // The first is busy with a segment while it is turned off and on.
        rig.transcriber.stop();
        let seen = first_dropped.clone();
        let loaded_after_free = Arc::new(AtomicBool::new(false));
        let noted = loaded_after_free.clone();
        let second = Fake { texts: vec!["Two."], gate: None, dropped: Arc::new(AtomicBool::new(false)) };
        rig.transcriber.start_with(Box::new(move || {
            noted.store(seen.load(Ordering::SeqCst), Ordering::SeqCst);
            Ok(Box::new(second) as Box<dyn Recognise>)
        }));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(rig.transcriber.status(), Status::Loading, "waiting on the old worker");
        go.send(()).unwrap();
        until("on again", || rig.transcriber.status() == Status::On);
        assert!(loaded_after_free.load(Ordering::SeqCst), "the old model was freed first");
    }

    /// Falling behind: the oldest go unheard, the status says so until the
    /// queue is empty, and what it cost is counted.
    #[test]
    fn behind_drops_the_oldest_and_says_so_until_caught_up() {
        let mut rig = rig();
        let (load, _, go) = gated(&["First.", "Old.", "Older.", "Newer.", "Newest."]);
        rig.transcriber.start_with(load);
        // The worker takes this one and waits on the gate with it...
        say(&rig.feed, piece(ada(), 0, 0.0, 2.0));
        until("on", || rig.transcriber.status() == Status::On);
        std::thread::sleep(Duration::from_millis(50));
        // ...while four minutes of speech arrive, twice the backlog.
        for (k, started) in [(1, 10.0), (2, 5.0), (3, 80.0), (4, 150.0)] {
            say(&rig.feed, piece(ada(), k, started, 60.0));
        }
        for _ in 0..3 {
            go.send(()).unwrap();
        }
        let events = settled(&mut rig.events);
        let texts: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Line(line) => Some(line.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["First.", "Newer.", "Newest."]);
        let statuses: Vec<&Status> = events
            .iter()
            .filter_map(|event| match event {
                Event::Status(status) => Some(status),
                _ => None,
            })
            .collect();
        assert_eq!(statuses[statuses.len() - 2..], [&Status::Behind, &Status::On]);
        assert_eq!(rig.transcriber.counts().dropped, 2);
    }

    /// Every status reaches a listener once, and a new listener hears the
    /// current one at once.
    #[test]
    fn a_status_is_sent_once_per_change() {
        let mut rig = rig();
        let (load, _) = fake(&[]);
        rig.transcriber.start_with(load);
        until("on", || rig.transcriber.status() == Status::On);
        rig.transcriber.stop();
        rig.transcriber.stop();
        let statuses = settled(&mut rig.events);
        assert_eq!(
            statuses,
            [Event::Status(Status::Off), Event::Status(Status::Loading), Event::Status(Status::On), Event::Status(Status::Off)]
        );
        let (tx, mut late) = unbounded();
        rig.transcriber.listen(tx);
        assert_eq!(next(&mut late), Event::Status(Status::Off));
    }

    #[test]
    fn the_flag_names_a_model_or_a_file() {
        assert_eq!(choose("parakeet-tdt-0.6b-v2"), Ok(Choice::Model(&super::super::models::MODELS[0])));
        assert_eq!(
            choose("/m/parakeet-tdt-0.6b-v2-Q8_0.f0d0e99cebb6d3b8.gguf"),
            Ok(Choice::File("/m/parakeet-tdt-0.6b-v2-Q8_0.f0d0e99cebb6d3b8.gguf".into()))
        );
        assert_eq!(choose("other.gguf"), Ok(Choice::File("other.gguf".into())));
        for bad in ["whisper", "", "model.bin"] {
            assert!(choose(bad).is_err(), "{bad:?}");
        }
    }

    /// A post reaches every listener even while nothing transcribes, and
    /// counts as no line.
    #[test]
    fn a_post_reaches_listeners_while_off() {
        let mut rig = rig();
        assert_eq!(next(&mut rig.events), Event::Status(Status::Off));
        let post = Post { at: at(1.0), tool: Some("kepler".to_string()), text: "two\nlines".to_string() };
        rig.transcriber.post(post.clone());
        assert_eq!(next(&mut rig.events), Event::Post(post));
        assert_eq!(rig.transcriber.counts().lines, 0);
        assert_eq!(rig.feed.generation(), 0, "nothing is fed");
    }

    #[test]
    fn a_post_shown_for_debugging_holds_no_text_and_no_tool() {
        let post = Post { at: at(0.0), tool: Some("kepler".to_string()), text: "the secret plan".to_string() };
        let shown = format!("{post:?} {:?}", Event::Post(post.clone()));
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("kepler"), "{shown}");
        assert!(shown.contains("15"), "its length: {shown}");
    }

    #[test]
    fn a_line_shown_for_debugging_holds_no_text() {
        let line = Line {
            started: at(0.0),
            length: Duration::from_secs(1),
            id: "a".repeat(64),
            own: false,
            name: Some("Ada".to_string()),
            text: "the secret plan".to_string(),
        };
        let shown = format!("{line:?} {:?}", Event::Line(line.clone()));
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("Ada"), "{shown}");
    }
}
