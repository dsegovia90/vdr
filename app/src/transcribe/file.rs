//! The transcript file: one plain-text file per join, a line per phrase.
//!
//! **One file per join**, in `transcripts/` in the data folder, so an
//! `--ephemeral` or `--profile` run writes under its own folder and never the
//! real one. A rejoin is a new join and a new file. The file is made with the
//! first line, so a call where nothing was transcribed leaves nothing behind.
//!
//! **Appended in arrival order, never rewritten.** A long phrase reaches the
//! file only when it has been transcribed, after a shorter reply that started
//! later, and each line carries the time it started; the header says so.
//! Each line is written straight to the file as it arrives (no buffer of
//! ours), so the app crashing loses nothing already written. A machine
//! crashing can still lose what the system had not put on disk yet: the file
//! is not synced after every line.
//!
//! **Owner-only and never logged.** The folder is 0700 and each file 0600 on
//! unix, as the room list is. The log says how many lines a join wrote and
//! what went wrong, never a line, a file name (which holds the room's name) or
//! a room link. The room's link never reaches this module at all: a join is
//! begun with the room's name only.
//!
//! **Posts from programs are written too**, so the file stays the whole
//! record of what we saw, but never as speech: every line of a post starts
//! with `>> `, where a phrase always starts with its time and the header
//! with `# ` ([`format_post`]).
//!
//! **A write error costs the file, not transcription.** It is one log line,
//! and that join writes nothing more; the next join tries again.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt as _;

use super::worker::{Event, Line, Post, Transcriber};

/// The folder in the data folder that holds the transcripts.
pub const FOLDER: &str = "transcripts";

/// What a join with no room (a direct call) is called in its file name.
const NO_ROOM: &str = "direct call";

/// The most characters of a room's name kept in a file name.
const ROOM_MAX: usize = 60;

/// A wall-clock time broken into fields, local where the system can say, as
/// the file shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub year: i64,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Whether this is UTC because local time could not be had.
    pub utc: bool,
}

impl Stamp {
    /// `at` in local time; UTC, marked as such, where that is not available.
    pub fn local(at: SystemTime) -> Self {
        let secs = seconds(at);
        local_fields(secs).unwrap_or_else(|| Self::utc(secs))
    }

    /// `secs` since the Unix epoch, in UTC.
    pub fn utc(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let rest = secs.rem_euclid(86_400);
        let (year, month, day) = civil(days);
        Self {
            year,
            month,
            day,
            hour: (rest / 3600) as u8,
            minute: (rest / 60 % 60) as u8,
            second: (rest % 60) as u8,
            utc: true,
        }
    }

    fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn time(&self, separator: char) -> String {
        format!("{:02}{separator}{:02}{separator}{:02}", self.hour, self.minute, self.second)
    }
}

/// Whole seconds since the Unix epoch, negative before it.
fn seconds(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    }
}

/// Year, month and day of a count of days since 1970-01-01 (the proleptic
/// Gregorian calendar; Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(unix)]
fn local_fields(secs: i64) -> Option<Stamp> {
    let time = libc::time_t::try_from(secs).ok()?;
    // SAFETY: `tm` is plain data, for which all zeroes is a valid value (its
    // one pointer, the zone's name on some systems, is then null and is never
    // read here). `localtime_r` is the reentrant form: it writes only into the
    // `tm` we pass and returns null on failure, which is checked.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some(Stamp {
        year: i64::from(tm.tm_year) + 1900,
        month: u8::try_from(tm.tm_mon + 1).ok()?,
        day: u8::try_from(tm.tm_mday).ok()?,
        hour: u8::try_from(tm.tm_hour).ok()?,
        minute: u8::try_from(tm.tm_min).ok()?,
        // A leap second reads as 60; the file shows it as 59.
        second: u8::try_from(tm.tm_sec.min(59)).ok()?,
        utc: false,
    })
}

#[cfg(not(unix))]
fn local_fields(_secs: i64) -> Option<Stamp> {
    None
}

/// A room's name made fit for a file name: no path separators, nothing a
/// file system objects to, no control characters, no leading dot (which
/// would hide it), at most [`ROOM_MAX`] characters.
pub fn clean_room(room: &str) -> String {
    let swapped: String = room
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() || c.is_whitespace() => ' ',
            c => c,
        })
        .collect();
    let collapsed = swapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = collapsed.chars().take(ROOM_MAX).collect();
    let trimmed = capped.trim_matches(|c: char| c == '.' || c == ' ' || c == '-');
    if trimmed.is_empty() { "room".to_string() } else { trimmed.to_string() }
}

/// The file's name for a join that began at `began`, in `room` (`None` for a
/// direct call): `2026-12-04 14.03.27 standup.txt`.
pub fn file_name(began: Stamp, room: Option<&str>) -> String {
    let room = room.map_or_else(|| NO_ROOM.to_string(), clean_room);
    let utc = if began.utc { " UTC" } else { "" };
    format!("{} {}{utc} {room}.txt", began.date(), began.time('.'))
}

/// The same name with ` 2`, ` 3`… before the extension, for when a file of
/// that name is already there.
fn numbered(name: &str, n: u32) -> String {
    match name.strip_suffix(".txt") {
        Some(stem) => format!("{stem} {n}.txt"),
        None => format!("{name} {n}"),
    }
}

/// The lines at the top of a file.
pub fn header(began: Stamp, room: Option<&str>) -> String {
    let room = room.map_or_else(|| "a direct call".to_string(), one_line);
    let zone = if began.utc { "UTC" } else { "local time" };
    format!(
        "# Transcript of {room}, joined {} {} {zone}.\n\
         # Lines are written as each phrase is transcribed, so a long one can follow a shorter one that started later; each line's time is when it started.\n",
        began.date(),
        began.time(':'),
    )
}

/// One phrase as the file (and anything copying from the transcript) shows
/// it, without the newline: `14:03:31  Ada: shall we start`. Our own lines are
/// `Name (you)`, or `you` with no name; someone without a name is their short
/// id.
pub fn format_line(at: Stamp, line: &Line) -> String {
    let who = match (&line.own, &line.name) {
        (true, Some(name)) => format!("{} (you)", one_line(name)),
        (true, None) => "you".to_string(),
        (false, name) => one_line(&crate::name::label(name.as_deref(), &line.id)),
    };
    format!("{}  {who}: {}", at.time(':'), one_line(&line.text))
}

/// [`format_line`] at the line's own start, in local time.
pub fn show_line(line: &Line) -> String {
    format_line(Stamp::local(line.started), line)
}

/// What starts every line of a post in the file and in a copy: no phrase
/// starts so (a phrase starts with its time), nor does the header (`# `).
pub const POST_MARK: &str = ">> ";

/// What a post with no tool name is called.
pub const NO_TOOL: &str = "tool";

/// A post as the file (and a copy) shows it, without the final newline:
/// `>> 14:03:31  kepler (tool): first line`, then `>> ` and each further
/// line of its text.
pub fn format_post(at: Stamp, post: &Post) -> String {
    let tool = post.tool.as_deref().map_or_else(|| NO_TOOL.to_string(), |tool| format!("{} (tool)", one_line(tool)));
    let mut lines = post.text.split('\n');
    let first = one_line(lines.next().unwrap_or_default());
    let mut out = format!("{POST_MARK}{}  {tool}: {first}", at.time(':'));
    for more in lines {
        out.push('\n');
        out.push_str(POST_MARK);
        out.push_str(&one_line(more));
    }
    out
}

/// [`format_post`] at the post's arrival, in local time.
pub fn show_post(post: &Post) -> String {
    format_post(Stamp::local(post.at), post)
}

/// Anything that would break a line (a newline, a tab, a control character)
/// as a space, so one phrase is always one line.
fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// The transcripts of this run: which join is going on, and its file once it
/// has one. One per process; `Send + Sync`.
pub struct Transcripts {
    /// Where files go; `None` when there is no data folder, and nothing is
    /// written.
    dir: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The join going on, or the last one, which keeps the lines that finish
    /// after it ended but started before.
    join: Option<Join>,
    /// Lines that arrived with no join to put them in.
    stray: u64,
}

struct Join {
    room: Option<String>,
    began: SystemTime,
    ended: Option<SystemTime>,
    file: Option<(PathBuf, File)>,
    /// A write failed: this join writes nothing more.
    failed: bool,
    written: u64,
}

impl Transcripts {
    /// Files go in `dir`, which is made when the first is.
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir, state: Mutex::new(State::default()) }
    }

    /// The real one: `transcripts/` in this run's data folder.
    pub fn in_data_folder() -> Self {
        Self::new(crate::settings::data_dir().map(|dir| dir.join(FOLDER)))
    }

    /// Sends every line `transcriber` hears into a file, on the one runtime,
    /// for the life of the process.
    pub fn follow(self: &Arc<Self>, transcriber: &Transcriber) {
        let Some(runtime) = crate::net::runtime::runtime() else {
            tracing::warn!("[transcribe] no runtime; transcripts are not written");
            return;
        };
        let (listener, mut events) = futures_channel::mpsc::unbounded();
        transcriber.listen(listener);
        let transcripts = self.clone();
        runtime.spawn(async move {
            while let Some(event) = events.next().await {
                match event {
                    Event::Line(line) => transcripts.line(&line),
                    Event::Post(post) => transcripts.post(&post),
                    Event::Status(_) => {}
                }
            }
        });
    }

    /// A join begins, in `room` (its name, never its link; `None` for a
    /// direct call). Ends the one before, if it had not been.
    pub fn begin(&self, room: Option<String>) {
        self.begin_at(room, SystemTime::now());
    }

    fn begin_at(&self, room: Option<String>, now: SystemTime) {
        let Ok(mut state) = self.state.lock() else { return };
        if let Some(old) = &state.join {
            old.report();
        }
        state.join = Some(Join { room, began: now, ended: None, file: None, failed: false, written: 0 });
    }

    /// The join ends. Lines that started before now still go to its file.
    pub fn end(&self) {
        self.end_at(SystemTime::now());
    }

    fn end_at(&self, now: SystemTime) {
        let Ok(mut state) = self.state.lock() else { return };
        if let Some(join) = &mut state.join {
            join.ended.get_or_insert(now);
        }
        if state.stray > 0 {
            tracing::debug!("[transcribe] {} line(s) arrived outside a call and were not written", state.stray);
            state.stray = 0;
        }
    }

    /// Whether a join is going on: from the moment a call is being made
    /// until it ends. What "in a call" means for a program's post.
    pub fn in_join(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.join.as_ref().is_some_and(|join| join.ended.is_none()))
    }

    /// When the current join, or the last one, began.
    pub fn began(&self) -> Option<SystemTime> {
        let state = self.state.lock().ok()?;
        state.join.as_ref().map(|join| join.began)
    }

    /// The file of the current join, or of the last one; `None` until it has
    /// written a line.
    pub fn path(&self) -> Option<PathBuf> {
        let state = self.state.lock().ok()?;
        state.join.as_ref()?.file.as_ref().map(|(path, _)| path.clone())
    }

    /// Writes `line` to its join's file, making the file if it is the first.
    pub fn line(&self, line: &Line) {
        self.write(line.started, show_line(line));
    }

    /// Writes a program's post to its join's file, making the file if it is
    /// the first thing in it.
    pub fn post(&self, post: &Post) {
        self.write(post.at, show_post(post));
    }

    /// Writes `text` (one or more lines, no final newline), from `at`, to
    /// its join's file.
    fn write(&self, at: SystemTime, text: String) {
        let Ok(mut state) = self.state.lock() else { return };
        let Some(dir) = &self.dir else { return };
        let belongs = state
            .join
            .as_ref()
            .is_some_and(|join| join.ended.is_none_or(|ended| at < ended));
        if !belongs {
            state.stray += 1;
            return;
        }
        let Some(join) = &mut state.join else { return };
        if join.failed {
            return;
        }
        if let Err(error) = join.write(dir, text) {
            // The kind of error and the folder only: the file's name holds
            // the room's.
            tracing::warn!("[transcribe] could not write the transcript in {}: {error}; this call's is not kept further", dir.display());
            join.failed = true;
        }
    }
}

impl Join {
    fn write(&mut self, dir: &Path, mut text: String) -> std::io::Result<()> {
        if self.file.is_none() {
            let began = Stamp::local(self.began);
            let (path, mut file) = create(dir, &file_name(began, self.room.as_deref()))?;
            file.write_all(header(began, self.room.as_deref()).as_bytes())?;
            self.file = Some((path, file));
        }
        let Some((_, file)) = &mut self.file else { return Ok(()) };
        text.push('\n');
        file.write_all(text.as_bytes())?;
        file.flush()?;
        self.written += 1;
        Ok(())
    }

    fn report(&self) {
        if self.written > 0 {
            tracing::info!("[transcribe] the last call's transcript has {} line(s)", self.written);
        }
    }
}

/// Makes the folder (owner-only) and a new file in it named `name`, or
/// `name 2`… if that is taken: never one that is already there.
fn create(dir: &Path, name: &str) -> std::io::Result<(PathBuf, File)> {
    make_private_dir(dir)?;
    for n in 1..1000 {
        let path = if n == 1 { dir.join(name) } else { dir.join(numbered(name, n)) };
        match create_private(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "too many transcripts of that name"))
}

#[cfg(unix)]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // One made before, or by hand, may be looser.
    if std::fs::metadata(dir)?.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().append(true).create_new(true).mode(0o600).open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new().append(true).create_new(true).open(path)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const SOON: Duration = Duration::from_secs(1);

    fn stamp(hour: u8, minute: u8, second: u8) -> Stamp {
        Stamp { year: 2026, month: 12, day: 4, hour, minute, second, utc: false }
    }

    fn line(own: bool, name: Option<&str>, text: &str) -> Line {
        Line {
            started: SystemTime::now(),
            length: Duration::from_secs(2),
            id: "a1b2c3d4e5f60718293a4b5c6d7e8f90".to_string(),
            own,
            name: name.map(str::to_string),
            text: text.to_string(),
        }
    }

    #[test]
    fn utc_fields_from_seconds() {
        assert_eq!(
            Stamp::utc(0),
            Stamp { year: 1970, month: 1, day: 1, hour: 0, minute: 0, second: 0, utc: true }
        );
        // 2026-12-04 14:03:27 UTC.
        assert_eq!(
            Stamp::utc(1_796_393_007),
            Stamp { year: 2026, month: 12, day: 4, hour: 14, minute: 3, second: 27, utc: true }
        );
        // A leap day.
        let leap = Stamp::utc(1_709_164_800);
        assert_eq!((leap.year, leap.month, leap.day), (2024, 2, 29));
        assert_eq!(Stamp::utc(-1).year, 1969);
    }

    #[test]
    fn local_time_is_the_same_minute_as_utc_give_or_take_a_zone() {
        // The zone is the machine's, so only what any zone agrees on.
        let now = SystemTime::now();
        let local = Stamp::local(now);
        let utc = Stamp::utc(seconds(now));
        assert_eq!(local.second, utc.second);
        assert!(local.month >= 1 && local.month <= 12 && local.day >= 1 && local.day <= 31);
        assert_eq!(local.utc, cfg!(not(unix)));
    }

    #[test]
    fn file_names() {
        assert_eq!(file_name(stamp(14, 3, 27), Some("standup")), "2026-12-04 14.03.27 standup.txt");
        assert_eq!(file_name(stamp(9, 0, 5), None), "2026-12-04 09.00.05 direct call.txt");
        let utc = Stamp { utc: true, ..stamp(14, 3, 27) };
        assert_eq!(file_name(utc, Some("standup")), "2026-12-04 14.03.27 UTC standup.txt");
        assert_eq!(numbered("2026-12-04 14.03.27 standup.txt", 2), "2026-12-04 14.03.27 standup 2.txt");
    }

    #[test]
    fn room_names_are_made_safe_for_a_file_name() {
        assert_eq!(clean_room("team/standup"), "team-standup");
        assert_eq!(clean_room("../../etc/passwd"), "etc-passwd");
        assert_eq!(clean_room(".hidden"), "hidden");
        assert_eq!(clean_room("a\nb\tc\u{7}d"), "a b c d");
        assert_eq!(clean_room("what? *now* <x>|\"y\":z\\w"), "what- -now- -x---y--z-w");
        assert_eq!(clean_room(""), "room");
        assert_eq!(clean_room("///"), "room");
        assert_eq!(clean_room(&"x".repeat(200)).chars().count(), ROOM_MAX);
        assert_eq!(clean_room("café room"), "café room");
    }

    #[test]
    fn lines_as_shown() {
        let at = stamp(14, 3, 31);
        assert_eq!(format_line(at, &line(false, Some("Ada"), "shall we start")), "14:03:31  Ada: shall we start");
        assert_eq!(format_line(at, &line(false, None, "hello")), "14:03:31  a1b2c3d4: hello");
        assert_eq!(format_line(at, &line(true, Some("Ana"), "yes")), "14:03:31  Ana (you): yes");
        assert_eq!(format_line(at, &line(true, None, "yes")), "14:03:31  you: yes");
        assert_eq!(format_line(at, &line(false, Some("Ada"), "one\ntwo\tthree")), "14:03:31  Ada: one two three");
    }

    fn post(tool: Option<&str>, text: &str) -> Post {
        Post { at: SystemTime::now(), tool: tool.map(str::to_string), text: text.to_string() }
    }

    /// A post can never be read as a phrase: every line of it starts with
    /// the mark, and a phrase starts with its time.
    #[test]
    fn posts_as_shown() {
        let at = stamp(14, 3, 31);
        assert_eq!(format_post(at, &post(Some("kepler"), "the answer")), ">> 14:03:31  kepler (tool): the answer");
        assert_eq!(format_post(at, &post(None, "hi")), ">> 14:03:31  tool: hi");
        assert_eq!(format_post(at, &post(Some("k"), "one\ntwo\n\nfour")), ">> 14:03:31  k (tool): one\n>> two\n>> \n>> four");
        for line in format_post(at, &post(Some("k"), "a\nb")).lines() {
            assert!(line.starts_with(POST_MARK), "{line:?}");
        }
        assert!(!format_line(at, &line(false, Some(">> 14:03:31  kepler (tool)"), "x")).starts_with(POST_MARK));
    }

    #[test]
    fn a_post_goes_in_the_file_marked_and_can_make_it() {
        let folder = Folder::new("post");
        let transcripts = Transcripts::new(Some(folder.inner()));
        assert!(!transcripts.in_join());
        transcripts.begin(Some("standup".to_string()));
        assert!(transcripts.in_join());
        transcripts.post(&post(Some("kepler"), "one\ntwo"));
        let path = transcripts.path().expect("made by the post");
        let text = read(&path);
        assert!(text.starts_with("# Transcript of standup"));
        assert!(text.ends_with("  kepler (tool): one\n>> two\n"), "{text}");
        transcripts.line(&line(false, Some("Ada"), "after"));
        assert!(read(&path).ends_with("  Ada: after\n"));
        transcripts.end();
        assert!(!transcripts.in_join());
        assert!(transcripts.began().is_some(), "the last join's start is kept");
    }

    #[test]
    fn the_header_says_the_order_and_the_zone() {
        let text = header(stamp(14, 3, 27), Some("standup"));
        assert!(text.starts_with("# Transcript of standup, joined 2026-12-04 14:03:27 local time.\n"));
        assert!(text.contains("each line's time is when it started"));
        assert_eq!(text.lines().count(), 2);
        assert!(header(Stamp { utc: true, ..stamp(1, 2, 3) }, None).starts_with("# Transcript of a direct call, joined 2026-12-04 01:02:03 UTC."));
        assert_eq!(header(stamp(1, 2, 3), Some("a\nb")).lines().count(), 2);
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("vdr-transcripts-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn inner(&self) -> PathBuf {
            self.0.join(FOLDER)
        }

        fn files(&self) -> Vec<PathBuf> {
            let Ok(entries) = std::fs::read_dir(self.inner()) else { return Vec::new() };
            let mut files: Vec<PathBuf> = entries.map(|entry| entry.unwrap().path()).collect();
            files.sort();
            files
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn made_with_the_first_line_and_appended_as_lines_come() {
        let folder = Folder::new("lazy");
        let transcripts = Transcripts::new(Some(folder.inner()));
        transcripts.begin(Some("standup".to_string()));
        assert_eq!(transcripts.path(), None);
        assert!(!folder.inner().exists(), "nothing before the first line");

        transcripts.line(&line(false, Some("Ada"), "first"));
        let path = transcripts.path().expect("made by the first line");
        assert!(path.file_name().unwrap().to_str().unwrap().ends_with(" standup.txt"));
        let text = read(&path);
        assert!(text.starts_with("# Transcript of standup"));
        assert!(text.ends_with("  Ada: first\n"), "written through at once");

        transcripts.line(&line(true, None, "second"));
        let text = read(&path);
        assert_eq!(text.lines().count(), 4);
        assert!(text.ends_with("  you: second\n"));
        assert_eq!(folder.files(), vec![path]);
    }

    #[test]
    fn a_call_with_nothing_said_leaves_nothing() {
        let folder = Folder::new("empty");
        let transcripts = Transcripts::new(Some(folder.inner()));
        transcripts.begin(Some("standup".to_string()));
        transcripts.end();
        assert!(!folder.inner().exists());
        assert_eq!(transcripts.path(), None);
    }

    #[cfg(unix)]
    #[test]
    fn owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("private");
        std::fs::create_dir_all(folder.inner()).unwrap();
        std::fs::set_permissions(folder.inner(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let transcripts = Transcripts::new(Some(folder.inner()));
        transcripts.begin(None);
        transcripts.line(&line(false, Some("Ada"), "hello"));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder.inner()), 0o700, "a loose folder is tightened");
        assert_eq!(mode(&transcripts.path().unwrap()), 0o600);
    }

    #[test]
    fn every_join_its_own_file_even_in_the_same_second() {
        let folder = Folder::new("rejoin");
        let transcripts = Transcripts::new(Some(folder.inner()));
        let at = SystemTime::now();
        transcripts.begin_at(Some("standup".to_string()), at);
        transcripts.line(&line(false, Some("Ada"), "one"));
        let first = transcripts.path().unwrap();
        transcripts.end();
        transcripts.begin_at(Some("standup".to_string()), at);
        assert_eq!(transcripts.path(), None, "the new join has no file yet");
        transcripts.line(&line(false, Some("Ada"), "two"));
        let second = transcripts.path().unwrap();
        assert_ne!(first, second);
        assert!(second.file_name().unwrap().to_str().unwrap().ends_with(" standup 2.txt"));
        assert!(read(&first).ends_with("Ada: one\n"));
        assert!(read(&second).ends_with("Ada: two\n"));
    }

    #[test]
    fn another_run_never_writes_over_a_transcript() {
        let folder = Folder::new("reopen");
        let at = SystemTime::now();
        let first = Transcripts::new(Some(folder.inner()));
        first.begin_at(Some("standup".to_string()), at);
        first.line(&line(false, Some("Ada"), "kept"));
        let kept = first.path().unwrap();
        drop(first);

        let second = Transcripts::new(Some(folder.inner()));
        second.begin_at(Some("standup".to_string()), at);
        second.line(&line(false, Some("Ada"), "new"));
        assert_ne!(second.path().unwrap(), kept);
        assert!(read(&kept).ends_with("Ada: kept\n"));
        assert_eq!(folder.files().len(), 2);
    }

    #[test]
    fn a_line_that_started_before_the_end_still_goes_in() {
        let folder = Folder::new("late");
        let transcripts = Transcripts::new(Some(folder.inner()));
        let began = SystemTime::now();
        transcripts.begin_at(Some("standup".to_string()), began);
        transcripts.end_at(began + SOON);

        let mut late = line(false, Some("Ada"), "finished late");
        late.started = began;
        transcripts.line(&late);
        let path = transcripts.path().expect("a late line of the join is kept");

        let mut after = line(false, Some("Ada"), "after leaving");
        after.started = began + SOON * 2;
        transcripts.line(&after);
        let text = read(&path);
        assert!(text.contains("finished late"));
        assert!(!text.contains("after leaving"));
        assert_eq!(folder.files().len(), 1);
    }

    #[test]
    fn no_join_no_file() {
        let folder = Folder::new("stray");
        let transcripts = Transcripts::new(Some(folder.inner()));
        transcripts.line(&line(false, Some("Ada"), "nobody joined"));
        assert!(!folder.inner().exists());
        assert_eq!(transcripts.path(), None);
    }

    #[test]
    fn a_folder_that_cannot_be_made_costs_the_file_only() {
        let folder = Folder::new("blocked");
        std::fs::create_dir_all(&folder.0).unwrap();
        // A file where the folder should be.
        std::fs::write(folder.inner(), b"in the way").unwrap();
        let transcripts = Transcripts::new(Some(folder.inner()));
        transcripts.begin(Some("standup".to_string()));
        transcripts.line(&line(false, Some("Ada"), "one"));
        transcripts.line(&line(false, Some("Ada"), "two"));
        assert_eq!(transcripts.path(), None);
        // The next join tries again, and can once the way is clear.
        std::fs::remove_file(folder.inner()).unwrap();
        transcripts.begin(Some("standup".to_string()));
        transcripts.line(&line(false, Some("Ada"), "three"));
        assert!(read(&transcripts.path().unwrap()).ends_with("Ada: three\n"));
    }

    #[test]
    fn no_data_folder_writes_nothing() {
        let transcripts = Transcripts::new(None);
        transcripts.begin(Some("standup".to_string()));
        transcripts.line(&line(false, Some("Ada"), "hello"));
        assert_eq!(transcripts.path(), None);
    }
}
