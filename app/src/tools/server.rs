//! The tool socket: a Unix domain socket in the data folder through which a
//! program on this computer follows the transcript and posts text back,
//! shown only to us. vdr knows nothing of what the program does with it:
//! lines out, text in.
//!
//! **Only while it is wanted.** No socket exists unless the Experimental
//! tab's switch (or `--tools`) is on *and* transcription is running (any
//! status but off, the rule that shows the panel's button), so a post always
//! has a panel to land in.
//!
//! **Owner-only, twice over.** The socket is made 0600 as soon as it is
//! bound, and every connection's peer is checked to be our own user
//! (`peer_cred`), which also covers the moment between the bind and the
//! change of mode, and any system that does not honour a socket file's mode
//! on connect (whether macOS does is not established here).
//!
//! **One vdr per data folder serves it, and a crash leaves nothing in the
//! way.** The server holds an exclusive lock on [`wire::LOCK`] beside the
//! socket for as long as it serves. `File::try_lock` is `flock(LOCK_EX |
//! LOCK_NB)` on Linux and Apple targets (read in std's
//! `sys/fs/unix.rs`), a lock on the open file description that the system
//! drops when the process ends however it ends. So a socket file found
//! while we hold the lock is stale, left by a run that died, and is
//! replaced; a lock held by someone else is a live vdr on the same folder,
//! whose socket is left alone, and the tab says so.
//!
//! **A slow or dead follower never slows anything.** Lines are serialised
//! once and offered to each follower's bounded queue with `try_send`; a full
//! queue drops that follower. The transcriber's own send to us is unbounded
//! and never waits, and every write to a socket happens in that
//! connection's task, with a timeout, holding no lock.
//!
//! **Nothing anyone says, and nothing a program posts, is logged**: counts
//! and lengths only, never a tool's name.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use futures_channel::mpsc::UnboundedSender;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use super::backlog::{self, Backlog};
use super::wire::{self, Code, Request};
use crate::transcribe::worker::{Event, Post, Status, Transcriber};

/// How many messages wait for a follower before it is dropped: minutes of
/// conversation at the rate people speak.
pub const QUEUE: usize = 256;

/// How long a program has to send its request after connecting.
const REQUEST_WAIT: Duration = Duration::from_secs(5);

/// How long one write to a program may take before it is let go.
const WRITE_WAIT: Duration = Duration::from_secs(10);

/// Takes a program's post: `Ok` once it is on its way to the panel, or why
/// not.
pub type Poster = Box<dyn Fn(Post) -> Result<(), Code> + Send + Sync>;

/// When the current or last join began, for where a follow may start.
pub type Began = Box<dyn Fn() -> Option<SystemTime> + Send + Sync>;

/// Where the socket stands, as the Experimental tab shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Serve {
    /// The switch is off.
    Off,
    /// On, waiting for transcription to run.
    Waiting,
    /// Serving at this path.
    Serving(PathBuf),
    /// Another vdr serves this data folder's socket.
    InUse,
    /// Could not serve, with why, fit to show.
    Failed(String),
}

/// What the tab draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub on: bool,
    pub serve: Serve,
}

/// The tool socket, held for the whole run. One per process; `Send + Sync`.
pub struct Tools {
    shared: Arc<Shared>,
}

struct Shared {
    /// Where the socket goes; `None` when there is no data folder.
    dir: Option<PathBuf>,
    handle: Option<Handle>,
    poster: Poster,
    began: Began,
    /// How many messages wait for each follower.
    queue: usize,
    hub: Mutex<Hub>,
    state: Mutex<State>,
}

/// What followers are sent. Never held across an await.
struct Hub {
    backlog: Backlog<Arc<str>>,
    followers: Vec<mpsc::Sender<Arc<str>>>,
}

struct State {
    on: bool,
    transcribing: bool,
    serving: Option<Serving>,
    serve: Serve,
    listeners: Vec<UnboundedSender<View>>,
    sent: Option<View>,
}

/// A socket being served: dropping the lock file lets another vdr have it.
struct Serving {
    path: PathBuf,
    /// The socket file's identity, so only ours is ever removed.
    inode: (u64, u64),
    accept: tokio::task::AbortHandle,
    _lock: File,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tools {
    /// The real one: its socket in this run's data folder, posts to
    /// `transcriber` while `transcripts` has a join going on, and lines from
    /// `transcriber`. `on` is the switch as saved, or `--tools`.
    pub fn start(transcriber: Arc<Transcriber>, transcripts: Arc<crate::transcribe::file::Transcripts>, on: bool) -> Arc<Self> {
        let Some(runtime) = crate::net::runtime::runtime() else {
            tracing::warn!("[tools] no runtime; the tool socket is not served");
            return Arc::new(Self::new(None, None, Box::new(|_| Err(Code::NotInCall)), Box::new(|| None), QUEUE));
        };
        let poster: Poster = {
            let transcriber = transcriber.clone();
            let transcripts = transcripts.clone();
            Box::new(move |post: Post| {
                if !transcripts.in_join() {
                    return Err(Code::NotInCall);
                }
                transcriber.post(post);
                Ok(())
            })
        };
        let began: Began = Box::new(move || transcripts.began());
        let tools = Arc::new(Self::new(crate::settings::data_dir(), Some(runtime.handle().clone()), poster, began, QUEUE));
        let (listener, mut events) = futures_channel::mpsc::unbounded();
        transcriber.listen(listener);
        let heard = tools.clone();
        runtime.spawn(async move {
            use futures_util::StreamExt as _;
            while let Some(event) = events.next().await {
                heard.note(&event);
            }
        });
        tools.set_on(on);
        tools
    }

    /// Serves in `dir` once on and transcribing, on `handle`'s runtime;
    /// with no runtime, never.
    pub fn new(dir: Option<PathBuf>, handle: Option<Handle>, poster: Poster, began: Began, queue: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                dir,
                handle,
                poster,
                began,
                queue,
                hub: Mutex::new(Hub { backlog: Backlog::new(wire::BACK_MAX, backlog::COUNT_MAX), followers: Vec::new() }),
                state: Mutex::new(State {
                    on: false,
                    transcribing: false,
                    serving: None,
                    serve: Serve::Off,
                    listeners: Vec::new(),
                    sent: None,
                }),
            }),
        }
    }

    /// The switch, as a person sets it. Saved by the caller.
    pub fn set_on(&self, on: bool) {
        let mut state = lock(&self.shared.state);
        if state.on != on {
            tracing::info!("[tools] switch {}", if on { "on" } else { "off" });
        }
        state.on = on;
        self.shared.reconcile(&mut state);
    }

    /// Whether transcription runs: the socket is served only while it does.
    pub fn set_transcribing(&self, transcribing: bool) {
        let mut state = lock(&self.shared.state);
        state.transcribing = transcribing;
        self.shared.reconcile(&mut state);
    }

    /// What the transcriber said: a status decides whether we serve, a line
    /// or a post goes to the backlog and every follower.
    pub fn note(&self, event: &Event) {
        match event {
            Event::Status(status) => self.set_transcribing(*status != Status::Off),
            Event::Line(line) => self.shared.offer(line.started, wire::line(line)),
            Event::Post(post) => self.shared.offer(post.at, wire::post(post)),
        }
    }

    /// Sends `listener` the view now, then each change of it until closed.
    pub fn watch(&self, listener: UnboundedSender<View>) {
        let mut state = lock(&self.shared.state);
        let now = View { on: state.on, serve: state.serve.clone() };
        if listener.unbounded_send(now.clone()).is_ok() {
            state.listeners.push(listener);
            state.sent = Some(now);
        }
    }

    /// Where the socket is served, if it is.
    #[cfg(test)]
    pub fn serving(&self) -> Option<PathBuf> {
        lock(&self.shared.state).serving.as_ref().map(|serving| serving.path.clone())
    }

    /// How many follow now: not those already gone, whose queue is let go
    /// at the next offer.
    #[cfg(test)]
    pub fn followers(&self) -> usize {
        lock(&self.shared.hub).followers.iter().filter(|follower| !follower.is_closed()).count()
    }
}

impl Shared {
    /// Serves or stops as the switch and transcription say, and tells the
    /// tab of a change.
    fn reconcile(self: &Arc<Self>, state: &mut State) {
        let want = state.on && state.transcribing;
        if want && state.serving.is_none() {
            match self.bind() {
                Ok(serving) => {
                    tracing::info!("[tools] serving at {}", serving.path.display());
                    state.serve = Serve::Serving(serving.path.clone());
                    state.serving = Some(serving);
                }
                Err(serve) => state.serve = serve,
            }
        } else if !want {
            if let Some(serving) = state.serving.take() {
                self.unbind(serving);
            }
            state.serve = if state.on { Serve::Waiting } else { Serve::Off };
        }
        let now = View { on: state.on, serve: state.serve.clone() };
        if state.sent.as_ref() != Some(&now) {
            state.listeners.retain(|listener| listener.unbounded_send(now.clone()).is_ok());
            state.sent = Some(now);
        }
    }

    /// Takes the lock, replaces a stale socket, binds and starts accepting.
    fn bind(self: &Arc<Self>) -> Result<Serving, Serve> {
        let Some(dir) = &self.dir else {
            return Err(Serve::Failed("there is no data folder".to_string()));
        };
        let Some(handle) = &self.handle else {
            return Err(Serve::Failed("there is no async runtime".to_string()));
        };
        let failed = |what: &str, error: std::io::Error| {
            tracing::warn!("[tools] could not {what}: {error}");
            Serve::Failed(format!("could not {what}: {error}"))
        };
        std::fs::create_dir_all(dir).map_err(|error| failed("make the data folder", error))?;
        let lock_file = open_lock(&dir.join(wire::LOCK)).map_err(|error| failed("open the lock file", error))?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                tracing::warn!("[tools] another vdr serves this data folder's tool socket; leaving it alone");
                return Err(Serve::InUse);
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(failed("lock the lock file", error)),
        }
        let path = dir.join(wire::SOCKET);
        remove_stale(&path).map_err(|error| failed("replace the old socket", error))?;
        let listener = std::os::unix::net::UnixListener::bind(&path).map_err(|error| failed("open the socket", error))?;
        let made = private(&path).and_then(|()| listener.set_nonblocking(true)).and_then(|()| inode(&path));
        let inode = match made {
            Ok(inode) => inode,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(failed("make the socket private", error));
            }
        };
        let shared = self.clone();
        let accept = handle.spawn(async move {
            let listener = match tokio::net::UnixListener::from_std(listener) {
                Ok(listener) => listener,
                Err(error) => {
                    tracing::warn!("[tools] could not listen: {error}");
                    return;
                }
            };
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        if !ours(&stream) {
                            tracing::warn!("[tools] refused a connection from another user");
                            continue;
                        }
                        tokio::spawn(serve(shared.clone(), stream));
                    }
                    Err(error) => {
                        tracing::warn!("[tools] could not accept: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
        Ok(Serving { path, inode, accept: accept.abort_handle(), _lock: lock_file })
    }

    /// Stops accepting, lets every follower go and removes our socket file.
    fn unbind(&self, serving: Serving) {
        serving.accept.abort();
        // Their queues end, so each connection's task finishes what it has
        // and closes.
        let gone = std::mem::take(&mut lock(&self.hub).followers).len();
        if inode(&serving.path).is_ok_and(|inode| inode == serving.inode) {
            let _ = std::fs::remove_file(&serving.path);
        }
        tracing::info!("[tools] stopped serving ({gone} follower(s) let go)");
    }

    /// Keeps `message` for followers to come and offers it to those here,
    /// dropping any whose queue is full or gone.
    fn offer(&self, at: SystemTime, message: String) {
        let message: Arc<str> = message.into();
        let mut hub = lock(&self.hub);
        hub.backlog.insert(at, message.clone(), SystemTime::now());
        let mut slow = 0;
        hub.followers.retain(|follower| match follower.try_send(message.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                slow += 1;
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
        if slow > 0 {
            tracing::warn!("[tools] dropped {slow} follower(s) that fell behind");
        }
    }

    /// A new follower's backlog, with its queue registered in the same step,
    /// so nothing is sent twice or missed between the two.
    fn follow(&self, back: Duration) -> (Vec<Arc<str>>, mpsc::Receiver<Arc<str>>) {
        let (sender, receiver) = mpsc::channel(self.queue);
        let cutoff = backlog::cutoff(SystemTime::now(), back, (self.began)());
        let mut hub = lock(&self.hub);
        let sent = hub.backlog.since(cutoff);
        hub.followers.push(sender);
        (sent, receiver)
    }
}

/// The lock file, made owner-only.
fn open_lock(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)
}

/// Removes a socket file left by a run that died. Called only with the lock
/// held, so no live vdr is serving it. Anything that is not a socket is left
/// where it is, and is an error.
fn remove_stale(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::FileTypeExt as _;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            tracing::info!("[tools] replacing a socket left by an earlier run");
            std::fs::remove_file(path)
        }
        Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "something that is not a socket is in its place")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// A file's device and inode.
fn inode(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::symlink_metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Whether the program at the other end runs as our user.
fn ours(stream: &UnixStream) -> bool {
    // SAFETY: `geteuid` takes nothing, cannot fail and touches no memory of
    // ours.
    let me = unsafe { libc::geteuid() };
    stream.peer_cred().is_ok_and(|peer| peer.uid() == me)
}

/// One connection: hello, one request, its answer.
async fn serve(shared: Arc<Shared>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    if !send(&mut write, &wire::hello()).await {
        return;
    }
    let mut reader = BufReader::new(read.take(wire::REQUEST_MAX as u64 + 1));
    let mut request = Vec::new();
    let request = match tokio::time::timeout(REQUEST_WAIT, reader.read_until(b'\n', &mut request)).await {
        Ok(Ok(0)) => return,
        // Cut off by the limit before its end.
        Ok(Ok(_)) if request.len() > wire::REQUEST_MAX && !request.ends_with(b"\n") => Err(Code::TooLong),
        Ok(Ok(_)) => match std::str::from_utf8(&request) {
            Ok(text) => wire::parse(text.trim_end_matches(['\n', '\r'])),
            Err(_) => Err(Code::BadRequest),
        },
        Ok(Err(_)) => return,
        Err(_) => Err(Code::BadRequest),
    };
    match request {
        Ok(Request::Follow { back }) => {
            let read = reader.into_inner().into_inner();
            follow(&shared, back, read, write).await;
        }
        Ok(Request::Post { text, tool }) => {
            let bytes = text.len();
            let answer = match (shared.poster)(Post { at: SystemTime::now(), tool, text }) {
                Ok(()) => {
                    tracing::info!("[tools] a post of {bytes} bytes");
                    wire::ok()
                }
                Err(code) => {
                    tracing::info!("[tools] refused a post: {}", code.as_str());
                    wire::error(code)
                }
            };
            send(&mut write, &answer).await;
            let _ = write.shutdown().await;
        }
        Err(code) => {
            tracing::debug!("[tools] a bad request: {}", code.as_str());
            send(&mut write, &wire::error(code)).await;
            let _ = write.shutdown().await;
        }
    }
}

/// Sends the backlog, then each new message, until the follower leaves,
/// stops reading, or is let go. Holds no lock while it waits.
async fn follow(shared: &Shared, back: Duration, mut read: tokio::net::unix::OwnedReadHalf, mut write: OwnedWriteHalf) {
    let (backlog, mut queue) = shared.follow(back);
    tracing::info!("[tools] a follower joined, {} in its backlog", backlog.len());
    for message in &backlog {
        if !send(&mut write, message).await {
            return;
        }
    }
    if !send(&mut write, &wire::caught_up()).await {
        return;
    }
    let mut scratch = [0u8; 256];
    loop {
        tokio::select! {
            next = queue.recv() => match next {
                Some(message) => {
                    if !send(&mut write, &message).await {
                        break;
                    }
                }
                None => break,
            },
            // Anything more it sends is ignored; its end is the follow's.
            read = read.read(&mut scratch) => match read {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            },
        }
    }
    tracing::info!("[tools] a follower left");
}

/// Writes one message and its newline; false once the program is gone or
/// too slow.
async fn send(write: &mut OwnedWriteHalf, message: &str) -> bool {
    let mut line = Vec::with_capacity(message.len() + 1);
    line.extend_from_slice(message.as_bytes());
    line.push(b'\n');
    matches!(tokio::time::timeout(WRITE_WAIT, write.write_all(&line)).await, Ok(Ok(())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::transcribe::worker::Line;

    /// A line as the transcriber would send it.
    fn said(id: &str, started: SystemTime, text: &str) -> Line {
        Line { started, length: Duration::from_secs(1), id: id.to_string(), own: false, name: Some("Ada".to_string()), text: text.to_string() }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            // Short: a socket's path has a limit of about a hundred bytes.
            let dir = PathBuf::from("/tmp").join(format!("vdr-tools-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Rig {
        tools: Tools,
        posts: Arc<Mutex<Vec<Post>>>,
        in_call: Arc<AtomicBool>,
        folder: Folder,
    }

    fn rig(name: &str, queue: usize) -> Rig {
        let folder = Folder::new(name);
        let posts = Arc::new(Mutex::new(Vec::new()));
        let in_call = Arc::new(AtomicBool::new(true));
        let poster: Poster = {
            let posts = posts.clone();
            let in_call = in_call.clone();
            Box::new(move |post| {
                if !in_call.load(Ordering::SeqCst) {
                    return Err(Code::NotInCall);
                }
                posts.lock().unwrap().push(post);
                Ok(())
            })
        };
        let tools = Tools::new(Some(folder.0.clone()), Some(Handle::current()), poster, Box::new(|| None), queue);
        Rig { tools, posts, in_call, folder }
    }

    impl Rig {
        fn serve(&self) -> PathBuf {
            self.tools.set_on(true);
            self.tools.set_transcribing(true);
            self.tools.serving().expect("serving")
        }
    }

    struct Client {
        lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
        write: OwnedWriteHalf,
    }

    impl Client {
        async fn connect(path: &Path) -> Self {
            let (read, write) = UnixStream::connect(path).await.expect("connects").into_split();
            let mut client = Self { lines: BufReader::new(read).lines(), write };
            let hello: serde_json::Value = serde_json::from_str(&client.next().await.expect("hello")).unwrap();
            assert_eq!(hello["type"], "hello");
            client
        }

        async fn ask(&mut self, request: &str) {
            self.write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        }

        async fn next(&mut self) -> Option<String> {
            tokio::time::timeout(Duration::from_secs(5), self.lines.next_line()).await.expect("in time").unwrap()
        }

        async fn next_json(&mut self) -> serde_json::Value {
            serde_json::from_str(&self.next().await.expect("a line")).unwrap()
        }
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn ago(secs: u64) -> SystemTime {
        SystemTime::now() - Duration::from_secs(secs)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn served_only_while_on_and_transcribing_owner_only_and_removed_after() {
        let rig = rig("serve", QUEUE);
        rig.tools.set_on(true);
        assert_eq!(rig.tools.serving(), None, "not while transcription is off");
        rig.tools.set_transcribing(true);
        let path = rig.tools.serving().expect("serving");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _client = Client::connect(&path).await;
        rig.tools.set_transcribing(false);
        assert_eq!(rig.tools.serving(), None);
        assert!(!path.exists(), "the socket goes with it");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn follow_gets_the_backlog_in_order_then_live_lines_and_posts() {
        let rig = rig("follow", QUEUE);
        let path = rig.serve();
        rig.tools.note(&Event::Line(said("a", ago(300), "too old")));
        rig.tools.note(&Event::Line(said("a", ago(20), "second")));
        rig.tools.note(&Event::Line(said("a", ago(30), "first")));
        let mut client = Client::connect(&path).await;
        client.ask(r#"{"type":"follow","back_ms":60000,"later":true}"#).await;
        assert_eq!(client.next_json().await["text"], "first");
        assert_eq!(client.next_json().await["text"], "second");
        assert_eq!(client.next_json().await["type"], "caught_up");
        rig.tools.note(&Event::Line(said("b", ago(1), "live")));
        let live = client.next_json().await;
        assert_eq!((live["type"].as_str(), live["text"].as_str(), live["id"].as_str()), (Some("line"), Some("live"), Some("b")));
        rig.tools.note(&Event::Post(Post { at: SystemTime::now(), tool: Some("kepler".to_string()), text: "answer".to_string() }));
        let posted = client.next_json().await;
        assert_eq!((posted["type"].as_str(), posted["tool"].as_str()), (Some("post"), Some("kepler")));
        // A status is not sent to followers.
        rig.tools.note(&Event::Status(Status::On));
        rig.tools.note(&Event::Line(said("b", ago(0), "after")));
        assert_eq!(client.next_json().await["text"], "after");
        assert_eq!(rig.tools.followers(), 1);
        drop(client);
        // Its end is noticed without anything to send it.
        until("the follower to leave", || rig.tools.followers() == 0).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_post_is_cleaned_answered_and_refused_outside_a_call() {
        let rig = rig("post", QUEUE);
        let path = rig.serve();
        let mut client = Client::connect(&path).await;
        client.ask(r#"{"type":"post","text":"one\r\ntwo\u0007","as":"kepler"}"#).await;
        assert_eq!(client.next_json().await, serde_json::json!({"type": "ok"}));
        assert_eq!(client.next().await, None, "closed after the answer");
        let posts = rig.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1);
        assert_eq!((posts[0].text.as_str(), posts[0].tool.as_deref()), ("one\ntwo", Some("kepler")));

        rig.in_call.store(false, Ordering::SeqCst);
        let mut client = Client::connect(&path).await;
        client.ask(r#"{"type":"post","text":"hello"}"#).await;
        let refused = client.next_json().await;
        assert_eq!((refused["type"].as_str(), refused["error"].as_str()), (Some("error"), Some("not_in_call")));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_bad_request_is_an_error_line_and_the_server_goes_on() {
        let rig = rig("bad", QUEUE);
        let path = rig.serve();
        for (request, code) in [
            ("not json", "bad_request"),
            (r#"{"type":"dance"}"#, "unknown_type"),
            (r#"{"type":"post","text":""}"#, "empty"),
        ] {
            let mut client = Client::connect(&path).await;
            client.ask(request).await;
            assert_eq!(client.next_json().await["error"], code, "{request}");
        }
        let mut client = Client::connect(&path).await;
        let huge = "x".repeat(wire::REQUEST_MAX + 10);
        client.ask(&huge).await;
        assert_eq!(client.next_json().await["error"], "too_long");
        let mut client = Client::connect(&path).await;
        client.ask(r#"{"type":"follow","back_ms":0}"#).await;
        assert_eq!(client.next_json().await["type"], "caught_up");
    }

    /// A follower that never reads is dropped, offering never waits on it,
    /// and another follower gets everything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stalled_follower_is_dropped_without_slowing_anyone() {
        let rig = rig("stall", 4);
        let path = rig.serve();
        let mut stalled = Client::connect(&path).await;
        stalled.ask(r#"{"type":"follow","back_ms":0}"#).await;
        assert_eq!(stalled.next_json().await["type"], "caught_up");
        let mut reader = Client::connect(&path).await;
        reader.ask(r#"{"type":"follow","back_ms":0}"#).await;
        assert_eq!(reader.next_json().await["type"], "caught_up");
        until("both following", || rig.tools.followers() == 2).await;

        let big = "y".repeat(4000);
        let started = std::time::Instant::now();
        let mut read = 0;
        for n in 0..400 {
            rig.tools.note(&Event::Line(said("a", SystemTime::now(), &format!("{n} {big}"))));
            // The reader keeps up, a line at a time.
            let line = reader.next_json().await;
            assert!(line["text"].as_str().unwrap().starts_with(&format!("{n} ")));
            read += 1;
        }
        assert_eq!(read, 400);
        assert!(started.elapsed() < Duration::from_secs(5), "offering never waited on the stalled one");
        assert_eq!(rig.tools.followers(), 1, "the stalled one was dropped");
        drop(stalled);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stale_socket_is_replaced() {
        let rig = rig("stale", QUEUE);
        std::fs::create_dir_all(&rig.folder.0).unwrap();
        let path = rig.folder.0.join(wire::SOCKET);
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "left behind, as by a crash");
        assert_eq!(rig.serve(), path);
        let _client = Client::connect(&path).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_vdr_on_the_folder_leaves_the_live_socket_alone() {
        let first = rig("twice", QUEUE);
        let path = first.serve();
        let posts = Arc::new(Mutex::new(Vec::new()));
        let second = Tools::new(Some(first.folder.0.clone()), Some(Handle::current()), Box::new(move |post| {
            posts.lock().unwrap().push(post);
            Ok(())
        }), Box::new(|| None), QUEUE);
        let (tx, mut views) = futures_channel::mpsc::unbounded();
        second.watch(tx);
        second.set_on(true);
        second.set_transcribing(true);
        assert_eq!(second.serving(), None);
        let mut last = None;
        while let Ok(view) = views.try_recv() {
            last = Some(view);
        }
        assert_eq!(last, Some(View { on: true, serve: Serve::InUse }));
        let _client = Client::connect(&path).await;
        // The first stops: the second can have it now.
        first.tools.set_on(false);
        second.set_transcribing(false);
        second.set_transcribing(true);
        assert_eq!(second.serving(), Some(path));
    }

    /// `vdr --post` and `vdr --follow`, as their client runs them.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_commands_reach_the_socket() {
        use super::super::cli::{Command, NO_VDR, Text, run_at};
        let rig = rig("cli", QUEUE);
        let path = rig.serve();
        rig.tools.note(&Event::Line(said("a", ago(5), "before")));

        let at = path.clone();
        let posted = tokio::task::spawn_blocking(move || {
            let post = Command::Post { text: Text::Stdin, tool: Some("kepler".to_string()) };
            run_at(post, &at, &mut Vec::new(), &mut std::io::Cursor::new(b"from\nstdin\n".to_vec()))
        })
        .await
        .unwrap();
        assert_eq!(posted, Ok(()));
        assert_eq!(rig.posts.lock().unwrap()[0].text, "from\nstdin");

        let at = path.clone();
        let follow = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let ended = run_at(Command::Follow { back: Duration::from_secs(60) }, &at, &mut out, &mut std::io::empty());
            (ended, String::from_utf8(out).unwrap())
        });
        until("the command to follow", || rig.tools.followers() == 1).await;
        rig.tools.note(&Event::Line(said("a", ago(0), "live")));
        // Stopping ends the follow, which says so.
        tokio::time::sleep(Duration::from_millis(100)).await;
        rig.tools.set_on(false);
        let (ended, out) = follow.await.unwrap();
        assert_eq!(ended.unwrap_err().code, NO_VDR);
        let kinds: Vec<String> = out
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["type"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(kinds, ["hello", "line", "caught_up", "line"]);
    }

    #[test]
    fn something_else_in_the_sockets_place_is_not_removed() {
        let folder = Folder::new("other");
        std::fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join(wire::SOCKET);
        std::fs::write(&path, b"mine").unwrap();
        assert!(remove_stale(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
    }
}
