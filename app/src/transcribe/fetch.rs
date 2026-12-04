//! Fetching, checking and deleting the speech models: the network and the
//! disk half of [`super::models`].
//!
//! **Never unasked.** Nothing here runs until a person asks for a model (the
//! settings tab, later) or the hidden command line does. Models live in
//! `models/` in the data folder, so an `--ephemeral` or `--profile` run
//! fetches into its own folder and never the real one.
//!
//! **The bytes collect in `<final>.part` beside the file**, and take the final
//! name only by a rename after the size and SHA-256 match the table. So the
//! final name never holds a half-written or unchecked file, and that is what
//! lets "ready" be decided from the name and length alone (see `models`).
//!
//! **Resumed, not restarted, after a break.** A 730 MB file on a link that
//! drops at 90% should not cost all of it again. What an attempt broke off
//! with stays in `.part`; the next one hashes it from disk (seconds), asks
//! for the rest with `Range`, and appends only if the answer joins exactly
//! there. A server that ignores the range sends the whole file, and that is
//! a restart. The final hash covers the joined file, so a bad join costs a
//! retry, never a wrong model. No `If-Range`: the URL is pinned to a
//! revision, whose file cannot change. A `.part` longer than the file, a
//! checksum that fails, or a cancel by the person deletes it: someone who
//! said stop should not keep hundreds of megabytes they cannot see.
//!
//! **One download of a model at a time, across processes too**: the `.part`
//! is locked while it is written, so the command line and the app (or two
//! clicks) cannot both append to it.
//!
//! **The log hears the model's id, sizes and the outcome**, and reasons never
//! carry the URL (reqwest's errors are stripped of it) or a path.
//!
//! The hidden command line, for testing without a window. Not in `--help`
//! (the app has none) nor in `args`'s listing:
//!
//! ```sh
//! vdr --model-list                                    # each model and its state
//! vdr --profile /tmp/m --model-fetch <id>             # progress on stdout; exits 0 once verified
//! ```

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_channel::mpsc::UnboundedSender;
use reqwest::header::{CONTENT_RANGE, RANGE};

use super::models::{self, Answer, Command, Model, Start, State, Throttle, MODELS};
use crate::update::verify::Hasher;

/// How model downloads name themselves to the server: the same public app
/// as the updater's `vdr-updater`, told apart.
const USER_AGENT: &str = "vdr-models";

/// The fastest progress reaches the interface.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// How much of a held `.part` is hashed between looks at a cancel.
const PIECE: usize = 1 << 20;

/// `models/` in the data folder.
pub fn models_dir() -> Option<PathBuf> {
    Some(crate::settings::data_dir()?.join("models"))
}

/// The updater's client setup (rustls, timeouts), with our own name.
/// https only, redirects included; only tests talk to a plain local server.
fn client(https_only: bool) -> Result<reqwest::Client, String> {
    crate::update::fetch::builder(USER_AGENT)
        .https_only(https_only)
        .build()
        .map_err(|error| format!("could not set up the connection ({error})"))
}

/// Why a download ended without a model.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The person stopped it; nothing is kept.
    Cancelled,
    /// A sentence a person can read.
    Failed(String),
}

fn failed(reason: impl Into<String>) -> Failure {
    Failure::Failed(reason.into())
}

/// Stops one download, from any thread, at once: even one waiting on a
/// stalled server.
#[derive(Default)]
pub struct Cancel(tokio::sync::Notify);

impl Cancel {
    pub fn cancel(&self) {
        // `notify_one` keeps the wake for a waiter that has not started
        // waiting yet, so a cancel is never lost to timing.
        self.0.notify_one();
    }

    async fn wait(&self) {
        self.0.notified().await;
    }
}

/// The length of the file at `path`, if there is one.
fn length(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().filter(|meta| meta.is_file()).map(|meta| meta.len())
}

/// Where `model` stands on disk in `dir`, from metadata alone.
pub fn on_disk(model: &Model, dir: Option<&Path>) -> State {
    match dir {
        Some(dir) if model.ready(length(&dir.join(model.final_name()))) => State::Ready,
        _ => State::Absent,
    }
}

/// Fetches `model` from `url` into `dir`, checks it against the table, and
/// returns where it now is. `progress` hears bytes held and the total.
pub async fn download(
    client: &reqwest::Client,
    model: &Model,
    url: &str,
    dir: &Path,
    cancel: &Cancel,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, Failure> {
    std::fs::create_dir_all(dir).map_err(|error| failed(format!("could not create the models folder ({error})")))?;
    let target = dir.join(model.final_name());
    if model.ready(length(&target)) {
        return Ok(target);
    }
    let part_path = dir.join(model.part_name());
    let part = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&part_path)
        .map_err(|error| failed(format!("could not open the download's file ({error})")))?;
    match part.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(failed("it is already being downloaded")),
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(failed(format!("could not lock the download's file ({error})")))
        }
    }
    let job = fetch_into(client, model, url, part, &part_path, &target, &mut progress);
    // Dropping the job mid-way closes the file, and with it the lock.
    let result = tokio::select! {
        biased;
        () = cancel.wait() => Err(Failure::Cancelled),
        result = job => result,
    };
    if result == Err(Failure::Cancelled) {
        let _ = std::fs::remove_file(&part_path);
    }
    result.map(|()| target)
}

async fn fetch_into(
    client: &reqwest::Client,
    model: &Model,
    url: &str,
    mut file: File,
    part_path: &Path,
    target: &Path,
    progress: &mut impl FnMut(u64, u64),
) -> Result<(), Failure> {
    let size = model.size;
    let write_error = |error: std::io::Error| failed(format!("could not write the model's file ({error})"));
    let held = file.metadata().map_err(write_error)?.len();
    let mut hasher = Hasher::default();
    let mut done = match models::start(held, size) {
        Start::Fresh => {
            file.set_len(0).map_err(write_error)?;
            0
        }
        start => {
            let held = if let Start::Resume(n) = start { n } else { size };
            hash_held(&mut file, &mut hasher, held).await.map_err(write_error)?;
            held
        }
    };
    tracing::info!("model {}: {size} bytes, {done} already here", model.id);
    progress(done, size);
    if done < size {
        let mut request = client.get(url);
        if done > 0 {
            request = request.header(RANGE, format!("bytes={done}-"));
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| failed(format!("could not reach the server ({})", error.without_url())))?;
        let status = response.status().as_u16();
        let range = response.headers().get(CONTENT_RANGE).and_then(|value| value.to_str().ok());
        match models::answer(status, range, done, size) {
            Ok(Answer::Rest) => {}
            Ok(Answer::Whole) => {
                file.set_len(0).map_err(write_error)?;
                hasher = Hasher::default();
                done = 0;
                progress(done, size);
            }
            Err(reason) => {
                // A range refused or answered with the wrong part says the
                // bytes held are not worth keeping; anything else (a 404, a
                // server error) says nothing about them.
                if status == 206 || status == 416 {
                    let _ = file.set_len(0);
                }
                return Err(failed(reason));
            }
        }
        if let Some(announced) = response.content_length() {
            if announced != size - done {
                return Err(failed(format!("the server offered {announced} bytes where {} were expected", size - done)));
            }
        }
        file.seek(SeekFrom::Start(done)).map_err(write_error)?;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| failed(format!("the download broke off ({}); it continues from there next time", error.without_url())))?
        {
            if done + chunk.len() as u64 > size {
                let _ = file.set_len(0);
                return Err(failed("the server sent more than the model's size"));
            }
            file.write_all(&chunk).map_err(write_error)?;
            hasher.update(&chunk);
            done += chunk.len() as u64;
            progress(done, size);
        }
        if done != size {
            return Err(failed(format!(
                "the download broke off at {done} of {size} bytes; it continues from there next time"
            )));
        }
        file.sync_all().map_err(write_error)?;
    }
    if hasher.finish() != model.sha256 {
        let _ = std::fs::remove_file(part_path);
        return Err(failed("the download did not match its checksum and was removed"));
    }
    std::fs::rename(part_path, target).map_err(|error| failed(format!("could not save the model ({error})")))?;
    Ok(())
}

/// Hashes the first `length` bytes of what an earlier attempt left, and
/// leaves the file positioned after them. Yields between pieces so that a
/// cancel is heard during the few seconds this takes.
async fn hash_held(file: &mut File, hasher: &mut Hasher, length: u64) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut buffer = vec![0u8; PIECE];
    let mut left = length;
    while left > 0 {
        let want = left.min(PIECE as u64) as usize;
        file.read_exact(&mut buffer[..want])?;
        hasher.update(&buffer[..want]);
        left -= want as u64;
        tokio::task::yield_now().await;
    }
    Ok(())
}

/// Removes `model`'s file and any unfinished download of it from `dir`.
pub fn remove(model: &Model, dir: &Path) -> Result<(), String> {
    for name in [model.final_name(), model.part_name()] {
        match std::fs::remove_file(dir.join(&name)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not remove the model ({error})")),
        }
    }
    Ok(())
}

/// Each model's id and where it stands, in table order.
pub type States = Vec<(&'static str, State)>;

/// The models for the interface: where each stands, and fetching, cancelling
/// and deleting them, each on a thread of its own. What changes reaches the
/// page as a whole [`States`] over the channel it gives, only when something
/// it draws changed.
#[derive(Clone)]
pub struct Models(Arc<Inner>);

struct Inner {
    dir: Option<PathBuf>,
    table: &'static [Model],
    url: Box<dyn Fn(&Model) -> String + Send + Sync>,
    https_only: bool,
    reporter: Mutex<Reporter>,
    jobs: Mutex<HashMap<&'static str, Arc<Cancel>>>,
}

struct Reporter {
    tx: UnboundedSender<States>,
    last: States,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Models {
    /// The table's models in the data folder, as they stand on disk now.
    pub fn start(tx: UnboundedSender<States>) -> Self {
        Self::open(tx, models_dir(), MODELS, Box::new(Model::url), true)
    }

    fn open(
        tx: UnboundedSender<States>,
        dir: Option<PathBuf>,
        table: &'static [Model],
        url: Box<dyn Fn(&Model) -> String + Send + Sync>,
        https_only: bool,
    ) -> Self {
        let first: States = table.iter().map(|model| (model.id, on_disk(model, dir.as_deref()))).collect();
        let _ = tx.unbounded_send(first.clone());
        Self(Arc::new(Inner {
            dir,
            table,
            url,
            https_only,
            reporter: Mutex::new(Reporter { tx, last: first }),
            jobs: Mutex::new(HashMap::new()),
        }))
    }

    pub fn states(&self) -> States {
        lock(&self.0.reporter).last.clone()
    }

    fn model(&self, id: &str) -> Option<&'static Model> {
        self.0.table.iter().find(|model| model.id == id)
    }

    fn set(&self, id: &str, state: State) {
        let mut reporter = lock(&self.0.reporter);
        let mut next = reporter.last.clone();
        if let Some(entry) = next.iter_mut().find(|(entry, _)| *entry == id) {
            entry.1 = state;
        }
        if next != reporter.last {
            // An error means the page is gone, and nobody is left to tell.
            let _ = reporter.tx.unbounded_send(next.clone());
            reporter.last = next;
        }
    }

    /// Fetches a model unless it is already being fetched.
    pub fn fetch(&self, id: &str) {
        let Some(model) = self.model(id) else { return };
        let cancel = {
            let mut jobs = lock(&self.0.jobs);
            if jobs.contains_key(model.id) {
                return;
            }
            let cancel = Arc::new(Cancel::default());
            jobs.insert(model.id, cancel.clone());
            cancel
        };
        self.set(model.id, State::Downloading { done: 0, total: model.size });
        let models = self.clone();
        spawn("model-fetch", move || {
            let mut job = Job { models: &models, model, state: None };
            job.state = Some(models.run(model, &cancel));
        });
    }

    fn run(&self, model: &'static Model, cancel: &Cancel) -> State {
        let Some(dir) = self.0.dir.clone() else {
            return State::Failed("There is no data folder to download into".into());
        };
        let Some(runtime) = crate::net::runtime::runtime() else {
            return State::Failed("The network runtime did not start".into());
        };
        let url = (self.0.url)(model);
        let mut throttle = Throttle::new(PROGRESS_EVERY);
        let result = runtime.block_on(async {
            let client = client(self.0.https_only).map_err(Failure::Failed)?;
            download(&client, model, &url, &dir, cancel, |done, total| {
                if throttle.pass(Instant::now(), done, total) {
                    self.set(model.id, State::Downloading { done, total });
                }
            })
            .await
        });
        match result {
            Ok(_) => {
                tracing::info!("model {}: verified, {} bytes", model.id, model.size);
                State::Ready
            }
            Err(Failure::Cancelled) => {
                tracing::info!("model {}: cancelled", model.id);
                State::Absent
            }
            Err(Failure::Failed(reason)) => {
                tracing::warn!("model {}: failed: {reason}", model.id);
                State::Failed(crate::update::capitalised(&reason))
            }
        }
    }

    /// Stops a model's download, if one is running; what it had is removed.
    #[allow(dead_code)] // its caller arrives with the settings tab
    pub fn cancel(&self, id: &str) {
        if let Some(cancel) = lock(&self.0.jobs).get(id) {
            cancel.cancel();
        }
    }

    /// Stops any download of the model and removes its files.
    #[allow(dead_code)] // its caller arrives with the settings tab
    pub fn delete(&self, id: &str) {
        let Some(model) = self.model(id) else { return };
        self.cancel(id);
        let models = self.clone();
        spawn("model-delete", move || {
            let Some(dir) = models.0.dir.as_deref() else { return };
            match remove(model, dir) {
                Ok(()) => {
                    tracing::info!("model {}: deleted", model.id);
                    models.set(model.id, State::Absent);
                }
                Err(reason) => {
                    tracing::warn!("model {}: {reason}", model.id);
                    models.set(model.id, State::Failed(crate::update::capitalised(&reason)));
                }
            }
        });
    }
}

/// Ends a fetch however its thread ends: a panic mid-way must not leave the
/// model drawn as downloading for ever, nor refuse every later fetch of it.
struct Job<'a> {
    models: &'a Models,
    model: &'static Model,
    state: Option<State>,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        let state = self.state.take().unwrap_or_else(|| State::Failed("The download stopped unexpectedly".into()));
        lock(&self.models.0.jobs).remove(self.model.id);
        self.models.set(self.model.id, state);
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(work) {
        tracing::warn!("could not start the {name} thread: {error}");
    }
}

/// Runs the hidden command line to its end and says how it went as an exit
/// status: 0 done, 1 the download failed, 2 a bad command line.
pub fn run(command: Result<Command, String>) -> i32 {
    let command = match command {
        Ok(command) => command,
        Err(error) => {
            eprintln!("vdr: {error}");
            return 2;
        }
    };
    let (tx, mut rx) = futures_channel::mpsc::unbounded();
    let models = Models::start(tx);
    let dir = models_dir();
    match command {
        Command::List => {
            if let Some(dir) = &dir {
                println!("models in {}", dir.display());
            }
            for (model, (_, state)) in MODELS.iter().zip(models.states()) {
                let state = match state {
                    State::Ready => "ready",
                    _ => "absent",
                };
                let default = if model.id == models::default_model().id { " (default)" } else { "" };
                println!("{}\t{}{default}\t{} MB\t{}\t{state}", model.id, model.name, model.megabytes(), model.licence);
            }
            0
        }
        Command::Fetch(model) => {
            let Some(runtime) = crate::net::runtime::runtime() else {
                eprintln!("vdr: could not start the async runtime");
                return 1;
            };
            if let Some(dir) = &dir {
                println!("fetching {} into {}", model.id, dir.display());
            }
            models.fetch(model.id);
            let mut shown = None;
            loop {
                let Some(states) = runtime.block_on(futures_util::StreamExt::next(&mut rx)) else { return 1 };
                let Some((_, state)) = states.into_iter().find(|(id, _)| *id == model.id) else { return 1 };
                match state {
                    State::Downloading { done, total } => {
                        let percent = models::permille(done, total) / 10;
                        if shown != Some(percent) {
                            shown = Some(percent);
                            println!("{percent:>3}%  {done} of {total} bytes");
                        }
                    }
                    State::Ready => {
                        println!("{} verified", model.id);
                        return 0;
                    }
                    State::Failed(reason) => {
                        eprintln!("vdr: {reason}");
                        return 1;
                    }
                    // The first state sent, before the fetch has begun.
                    State::Absent if shown.is_none() => {}
                    State::Absent => return 1,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::verify::sha256;
    use std::io::BufRead;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// What the test server does with one request.
    struct Reply {
        status: &'static str,
        headers: Vec<String>,
        body: Vec<u8>,
        /// Send only this much of the body, then close.
        cut: Option<usize>,
        /// Send this much, then stall this long before closing.
        stall: Option<(usize, Duration)>,
    }

    impl Reply {
        fn ok(body: &[u8]) -> Self {
            Self { status: "200 OK", headers: vec![format!("Content-Length: {}", body.len())], body: body.to_vec(), cut: None, stall: None }
        }
    }

    /// A plain HTTP/1.1 server on a local port, one connection at a time,
    /// answering each request with `route(path, range)`.
    struct Server {
        port: u16,
        requests: Arc<AtomicUsize>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn start(route: impl Fn(&str, Option<u64>) -> Reply + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (count, log) = (requests.clone(), seen.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    count.fetch_add(1, Ordering::SeqCst);
                    serve(stream, &route, &log);
                }
            });
            Self { port, requests, seen }
        }

        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }
    }

    fn serve(mut stream: TcpStream, route: &impl Fn(&str, Option<u64>) -> Reply, seen: &Mutex<Vec<String>>) {
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        if reader.read_line(&mut first).is_err() {
            return;
        }
        let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
        let mut range = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            lock(seen).push(line.trim().to_string());
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                range = value.trim().trim_end_matches('-').parse().ok();
            }
        }
        let reply = route(&path, range);
        let mut head = format!("HTTP/1.1 {}\r\nConnection: close\r\n", reply.status);
        for header in &reply.headers {
            head.push_str(header);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        match (reply.cut, reply.stall) {
            (Some(cut), _) => {
                let _ = stream.write_all(&reply.body[..cut]);
            }
            (None, Some((sent, wait))) => {
                let _ = stream.write_all(&reply.body[..sent]);
                let _ = stream.flush();
                std::thread::sleep(wait);
            }
            (None, None) => {
                let _ = stream.write_all(&reply.body);
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    /// A body of `size` bytes that is not all one value.
    fn body(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn model_for(body: &[u8]) -> Model {
        Model {
            id: "test-model",
            name: "Test model",
            repo: "test",
            revision: "0000000000000000000000000000000000000000",
            file: "test.gguf",
            size: body.len() as u64,
            sha256: sha256(body),
            licence: "MIT",
            attribution: "Test model.",
            invents_fillers: false,
        }
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vdr-models-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// As `main` does: with both rustls backends in the tree, none is chosen
    /// for us, and a client cannot be built without one.
    fn runtime() -> tokio::runtime::Runtime {
        let _ = moq_tokio::rustls::crypto::aws_lc_rs::default_provider().install_default();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    fn fetch(model: &Model, url: &str, dir: &Path) -> Result<PathBuf, Failure> {
        let runtime = runtime();
        let client = client(false).unwrap();
        runtime.block_on(download(&client, model, url, dir, &Cancel::default(), |_, _| {}))
    }

    #[test]
    fn a_good_download_is_saved_under_its_final_name_only() {
        let data = body(300_000);
        let served = data.clone();
        let server = Server::start(move |_, _| Reply::ok(&served));
        let model = model_for(&data);
        let dir = folder("good");
        let path = fetch(&model, &server.url("/m"), &dir).unwrap();
        assert_eq!(path, dir.join(model.final_name()));
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(!dir.join(model.part_name()).exists());
        assert_eq!(on_disk(&model, Some(&dir)), State::Ready);
        assert!(lock(&server.seen).iter().any(|line| line == "user-agent: vdr-models"), "{:?}", lock(&server.seen));
        // Already there: no second request.
        fetch(&model, &server.url("/m"), &dir).unwrap();
        assert_eq!(server.requests.load(Ordering::SeqCst), 1);
        remove(&model, &dir).unwrap();
        assert_eq!(on_disk(&model, Some(&dir)), State::Absent);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_hash_leaves_nothing() {
        let data = body(50_000);
        let mut other = data.clone();
        other[1000] ^= 1;
        let server = Server::start(move |_, _| Reply::ok(&other));
        let model = model_for(&data);
        let dir = folder("hash");
        let result = fetch(&model, &server.url("/m"), &dir);
        assert_eq!(result, Err(failed("the download did not match its checksum and was removed")));
        assert!(!dir.join(model.final_name()).exists());
        assert!(!dir.join(model.part_name()).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_size_is_refused_before_writing() {
        let data = body(50_000);
        let longer = body(60_000);
        let server = Server::start(move |_, _| Reply::ok(&longer));
        let model = model_for(&data);
        let dir = folder("size");
        assert!(matches!(fetch(&model, &server.url("/m"), &dir), Err(Failure::Failed(_))));
        assert!(!dir.join(model.final_name()).exists());
        assert_eq!(length(&dir.join(model.part_name())), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_short_file_is_kept_and_resumed_from_where_it_broke() {
        let data = body(200_000);
        let served = data.clone();
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let asked = ranges.clone();
        let server = Server::start(move |_, range| {
            lock(&asked).push(range);
            match range {
                None => Reply { cut: Some(80_000), ..Reply::ok(&served) },
                Some(from) => {
                    let from = from as usize;
                    Reply {
                        status: "206 Partial Content",
                        headers: vec![
                            format!("Content-Length: {}", served.len() - from),
                            format!("Content-Range: bytes {from}-{}/{}", served.len() - 1, served.len()),
                        ],
                        body: served[from..].to_vec(),
                        cut: None,
                        stall: None,
                    }
                }
            }
        });
        let model = model_for(&data);
        let dir = folder("short");
        let first = fetch(&model, &server.url("/m"), &dir);
        assert!(matches!(&first, Err(Failure::Failed(reason)) if reason.contains("broke off")), "{first:?}");
        assert!(!dir.join(model.final_name()).exists());
        let held = length(&dir.join(model.part_name())).unwrap();
        assert!(held > 0 && held <= 80_000, "{held}");
        let path = fetch(&model, &server.url("/m"), &dir).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(*lock(&ranges), vec![None, Some(held)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_server_that_ignores_the_range_restarts_the_file() {
        let data = body(100_000);
        let served = data.clone();
        let server = Server::start(move |_, _| Reply::ok(&served));
        let model = model_for(&data);
        let dir = folder("norange");
        std::fs::create_dir_all(&dir).unwrap();
        // Held bytes that are wrong: a restart replaces them, so the hash passes.
        std::fs::write(dir.join(model.part_name()), vec![9u8; 30_000]).unwrap();
        let path = fetch(&model, &server.url("/m"), &dir).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_part_longer_than_the_file_is_started_again() {
        let data = body(10_000);
        let served = data.clone();
        let server = Server::start(move |_, range| {
            assert_eq!(range, None, "nothing held is asked to be continued");
            Reply::ok(&served)
        });
        let model = model_for(&data);
        let dir = folder("long");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(model.part_name()), vec![1u8; 20_000]).unwrap();
        let path = fetch(&model, &server.url("/m"), &dir).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_whole_part_is_only_checked() {
        let data = body(10_000);
        let server = Server::start(|_, _| panic!("no request for a file already held"));
        let model = model_for(&data);
        let dir = folder("whole");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(model.part_name()), &data).unwrap();
        fetch(&model, &server.url("/m"), &dir).unwrap();
        assert_eq!(server.requests.load(Ordering::SeqCst), 0);
        assert_eq!(on_disk(&model, Some(&dir)), State::Ready);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_redirect_is_followed() {
        let data = body(20_000);
        let served = data.clone();
        let port = Arc::new(Mutex::new(0u16));
        let at = port.clone();
        let server = Server::start(move |path, _| match path {
            "/moved" => Reply {
                status: "302 Found",
                headers: vec![format!("Location: http://127.0.0.1:{}/here", *lock(&at)), "Content-Length: 0".into()],
                body: Vec::new(),
                cut: None,
                stall: None,
            },
            _ => Reply::ok(&served),
        });
        *lock(&port) = server.port;
        let model = model_for(&data);
        let dir = folder("redirect");
        let path = fetch(&model, &server.url("/moved"), &dir).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(server.requests.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancel_stops_a_stalled_download_and_keeps_nothing() {
        let data = body(100_000);
        let served = data.clone();
        let server = Server::start(move |_, _| Reply { stall: Some((40_000, Duration::from_secs(5))), ..Reply::ok(&served) });
        let model = model_for(&data);
        let dir = folder("cancel");
        let cancel = Arc::new(Cancel::default());
        let later = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            later.cancel();
        });
        let runtime = runtime();
        let began = Instant::now();
        let client = client(false).unwrap();
        let mut heard = 0;
        let result = runtime.block_on(download(&client, &model, &server.url("/m"), &dir, &cancel, |done, _| heard = done));
        assert_eq!(result, Err(Failure::Cancelled));
        assert!(began.elapsed() < Duration::from_secs(3), "the cancel did not wait for the stall");
        assert!(heard > 0, "it was under way");
        assert!(!dir.join(model.final_name()).exists());
        assert!(!dir.join(model.part_name()).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_download_of_a_model_at_a_time() {
        let data = body(1000);
        let model = model_for(&data);
        let dir = folder("lock");
        std::fs::create_dir_all(&dir).unwrap();
        let held = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(model.part_name())).unwrap();
        held.lock().unwrap();
        let result = fetch(&model, "http://127.0.0.1:9/never", &dir);
        assert_eq!(result, Err(failed("it is already being downloaded")));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_model_client_talks_only_https() {
        let runtime = runtime();
        let client = client(true).unwrap();
        let error = runtime.block_on(client.get("http://127.0.0.1:9/").send()).unwrap_err();
        assert!(error.is_builder(), "refused before connecting: {error}");
    }

    #[test]
    fn the_handle_reports_fetches_and_deletes() {
        let data = body(150_000);
        let served = data.clone();
        let server = Server::start(move |_, _| Reply::ok(&served));
        let table: &'static [Model] = Box::leak(vec![model_for(&data)].into_boxed_slice());
        let dir = folder("handle");
        let url = server.url("/m");
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        let models = Models::open(tx, Some(dir.clone()), table, Box::new(move |_| url.clone()), false);
        let next = |rx: &mut futures_channel::mpsc::UnboundedReceiver<States>| {
            runtime().block_on(futures_util::StreamExt::next(rx)).unwrap().remove(0).1
        };
        assert_eq!(next(&mut rx), State::Absent);
        models.fetch("test-model");
        let mut state = next(&mut rx);
        while matches!(state, State::Downloading { .. }) {
            state = next(&mut rx);
        }
        assert_eq!(state, State::Ready);
        assert_eq!(models.states(), vec![("test-model", State::Ready)]);
        models.delete("test-model");
        assert_eq!(next(&mut rx), State::Absent);
        assert!(!dir.join(table[0].final_name()).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
