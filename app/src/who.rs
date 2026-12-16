//! `vdr --who <room>`: who is in a room, read without joining it, printed,
//! and the process ends. For a status-bar plugin or a script, so it opens no
//! window, no camera, no microphone and no speaker, and starts none of what a
//! call starts (the updater, keep-awake, the settings).
//!
//! The network half is `net::roster`; this is everything that can be tested
//! without a socket: the command line, which remembered room a name means,
//! when the room has been watched long enough, and what is printed.
//!
//! **Its own command line, read before anything else**, rather than more of
//! `args::Args`. The app's parser forgives a bad flag with a log line, which
//! suits a window someone is looking at; a script needs a bad argument to fail
//! with an exit code it can test. And this mode has to decide where the log
//! goes before logging starts: never the app's log file, which a second
//! process would rotate away from under a running call.

use std::time::{Duration, Instant};

use crate::recent::{RecentRooms, Room};

/// Exit status: the room was read, empty or not.
pub const READ: i32 = 0;
/// Exit status: could not tell who is there. The relay could not be reached,
/// turned us away, or did not answer within the timeout.
pub const UNTOLD: i32 = 1;
/// Exit status: the command line was not one this mode takes, or the room
/// named is not one of the recent rooms, or is more than one.
pub const BAD_ARGS: i32 = 2;

/// How long the whole run may take by default: connecting, the room going
/// quiet, and everyone's presence arriving.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The longest `--timeout` taken. A plugin that asks for longer has hung.
const TIMEOUT_MAX: Duration = Duration::from_secs(120);

/// How long the set of people announced must stay unchanged before it is
/// taken as the room. The relay sends who is there as soon as the session
/// starts, one round trip on a far relay; a second is several of those.
pub const SETTLE: Duration = Duration::from_secs(1);

/// How long the set may stay unchanged with someone's presence still
/// missing before they are listed without it. A presence document is said
/// again every two seconds, and a read that starts just after a change of
/// route can wait for that (`call.rs`, `Said`), so this is a little more.
pub const PATIENCE: Duration = Duration::from_millis(2500);

/// Which room was asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Wanted {
    /// A room URL, as `--relay` takes it. Can carry a token: never printed.
    Url(url::Url),
    /// A room's name in the recent rooms list (`rooms.json`), optionally as
    /// `name@host` where two relays have a room of that name.
    Name(String),
}

/// What `--who` was asked.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub room: Wanted,
    /// One JSON object on stdout instead of lines.
    pub json: bool,
    /// The whole run's bound.
    pub timeout: Duration,
}

/// The command line in `--who` mode, or `None` when `--who` is not on it
/// and the app should start as usual. `Some(Err)` is a bad command line,
/// said in words.
pub fn parse(args: &[String]) -> Option<Result<Request, String>> {
    if !args.iter().any(|arg| arg == "--who") {
        return None;
    }
    Some(parse_who(args))
}

fn parse_who(args: &[String]) -> Result<Request, String> {
    let mut room = None;
    let mut json = false;
    let mut timeout = TIMEOUT;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--who" => {
                let value = args.next().ok_or("--who needs a room: its URL or its name in your recent rooms")?;
                if room.is_some() {
                    return Err("--who takes one room".to_string());
                }
                room = Some(wanted(value)?);
            }
            "--json" => json = true,
            "--timeout" => {
                let value = args.next().ok_or("--timeout needs a number of seconds")?;
                timeout = seconds(value)?;
            }
            // Read by `settings::data_dir` from the raw arguments: which
            // folder's `rooms.json` a name is looked up in.
            "--profile" => {
                args.next().ok_or("--profile needs a folder")?;
            }
            other => return Err(format!("--who does not take {other}")),
        }
    }
    let room = room.ok_or("--who needs a room")?;
    Ok(Request { room, json, timeout })
}

/// A room URL when it has a scheme, else a name. A URL that is not a relay's
/// is an error rather than a name, since that is what it was meant to be.
/// The error never repeats the text, which may hold a token.
fn wanted(text: &str) -> Result<Wanted, String> {
    if text.contains("://") {
        return crate::args::relay_url(text)
            .map(Wanted::Url)
            .map_err(|_| "--who: that is not a room URL (http, https or iroh)".to_string());
    }
    let name = text.trim();
    if name.is_empty() || name.starts_with("--") {
        return Err("--who needs a room: its URL or its name in your recent rooms".to_string());
    }
    Ok(Wanted::Name(name.to_string()))
}

fn seconds(text: &str) -> Result<Duration, String> {
    let secs: f64 = text.trim().parse().map_err(|_| format!("--timeout {text:?} is not a number of seconds"))?;
    if !secs.is_finite() || secs <= 0.0 {
        return Err("--timeout must be more than zero seconds".to_string());
    }
    if secs > TIMEOUT_MAX.as_secs_f64() {
        return Err(format!("--timeout is at most {} seconds", TIMEOUT_MAX.as_secs()));
    }
    Ok(Duration::from_secs_f64(secs))
}

/// How a remembered room is named on the command line: `name@host`, as the
/// list shows the two. Neither part is secret; the list shows both.
fn qualified(room: &Room) -> String {
    format!("{}@{}", room.name(), room.host())
}

/// The remembered room `wanted` names: by its name as the list shows it, or
/// by `name@host` where that alone is ambiguous. Exact, then ignoring case.
/// An unknown or ambiguous name is an error naming the rooms by name and host
/// only, never by link.
pub fn choose<'a>(rooms: &'a RecentRooms, wanted: &str) -> Result<&'a Room, String> {
    let rooms = rooms.rooms();
    let exact: Vec<&Room> = rooms.iter().filter(|room| room.name() == wanted || qualified(room) == wanted).collect();
    let found = if exact.is_empty() {
        rooms
            .iter()
            .filter(|room| room.name().eq_ignore_ascii_case(wanted) || qualified(room).eq_ignore_ascii_case(wanted))
            .collect()
    } else {
        exact
    };
    match found.as_slice() {
        [room] => Ok(room),
        [] if rooms.is_empty() => Err(format!("no recent room is called {wanted:?}: there are no recent rooms")),
        [] => {
            let names: Vec<String> = rooms.iter().map(qualified).collect();
            Err(format!("no recent room is called {wanted:?}; recent rooms: {}", names.join(", ")))
        }
        several => {
            let names: Vec<String> = several.iter().map(|room| qualified(room)).collect();
            Err(format!("{wanted:?} is more than one recent room; say which: {}", names.join(", ")))
        }
    }
}

/// When the room has been watched long enough to say who is in it.
///
/// **A timer, because nothing says the list is complete.** moq-lite-05 does
/// tell a subscriber how many broadcasts its first batch of announcements
/// holds, but moq-net 0.3 reads that count and does not pass it on (read in
/// its `lite/subscriber.rs`). So the room is taken as read once nothing has
/// changed for [`SETTLE`] and everyone's presence has arrived, or once
/// nothing has changed for [`PATIENCE`] with some still missing.
#[derive(Debug)]
pub struct Settle {
    settle: Duration,
    patience: Duration,
    connected: Option<Instant>,
    last: Option<Instant>,
}

impl Settle {
    pub fn new(settle: Duration, patience: Duration) -> Self {
        Self { settle, patience: patience.max(settle), connected: None, last: None }
    }

    /// The session came up at `now`: the quiet is counted from here.
    pub fn connected(&mut self, now: Instant) {
        self.connected = Some(now);
        self.last = Some(now);
    }

    /// Someone came, went, or was first heard from.
    pub fn changed(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// Whether what is known now is the room: `heard` is whether everyone
    /// listed has said who they are.
    pub fn done(&self, now: Instant, heard: bool) -> bool {
        let Some(last) = self.last else { return false };
        let quiet = now.saturating_duration_since(last);
        quiet >= self.patience || (heard && quiet >= self.settle)
    }

    /// At the timeout: whether what is known can still be told as the room.
    /// Only when the session was up for at least the settle time; a session
    /// that came up a moment before the timeout has not heard the room yet,
    /// and saying "empty" then would be a guess.
    pub fn tellable(&self, now: Instant) -> bool {
        self.connected.is_some_and(|at| now.saturating_duration_since(at) >= self.settle)
    }
}

/// Someone in the room, as their presence describes them. The facts are
/// `None` when their presence did not arrive in time.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Person {
    /// Their endpoint id, in full: the one thing that identifies them.
    pub id: String,
    /// What they call themselves, cleaned (`name::clean`); `None` for none.
    pub name: Option<String>,
    pub camera: Option<bool>,
    pub mic: Option<bool>,
    pub sharing: Option<bool>,
    /// The subroom they are in; `None` for the main room, or not heard.
    pub subroom: Option<String>,
    /// Whether they host the room for when the relay is down.
    pub hosting: Option<bool>,
}

impl Person {
    /// Someone announced whose presence has not been read.
    pub fn unheard(id: &str) -> Self {
        Self { id: id.to_string(), name: None, camera: None, mic: None, sharing: None, subroom: None, hosting: None }
    }

    /// How the app labels them: name, else short id.
    pub fn label(&self) -> String {
        crate::name::label(self.name.as_deref(), &self.id)
    }
}

/// The order people are printed in: by label ignoring case, then id, so
/// two runs over the same room print the same lines.
pub fn sort(people: &mut [Person]) {
    people.sort_by_cached_key(|person| (person.label().to_lowercase(), person.id.clone()));
}

/// The default output: a count, then one label per line.
pub fn text(people: &[Person]) -> String {
    let mut out = match people.len() {
        1 => "1 person\n".to_string(),
        n => format!("{n} people\n"),
    };
    for person in people {
        out.push_str(&person.label());
        out.push('\n');
    }
    out
}

/// The `--json` output: one object, one line. Its shape is documented in
/// `docs/who.md` and scripted against, so a field is added, never renamed.
pub fn json(people: &[Person]) -> String {
    #[derive(serde::Serialize)]
    struct Roster<'a> {
        count: usize,
        people: &'a [Person],
    }
    let roster = Roster { count: people.len(), people };
    // Plain strings, booleans and nulls: serialising cannot fail.
    let mut out = serde_json::to_string(&roster).unwrap_or_else(|_| "{}".to_string());
    out.push('\n');
    out
}

/// Whether `url` is a room a person hosts (`--host`, or a member hosting
/// it): one with a door. Such a host counts every session it accepts as a
/// guest, on its Network tab and in the border on its own tile, so reading
/// the room there would be seen. A relay has no such count.
pub fn hosted(url: &url::Url) -> bool {
    url.query_pairs().any(|(key, _)| key == crate::net::door::PARAM)
}

/// Logs to stderr only, `error` and worse unless `RUST_LOG` says otherwise:
/// stdout is the answer, and the app's log file belongs to the app.
pub fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("error"));
    tracing_subscriber::fmt().with_writer(std::io::stderr).with_env_filter(filter).init();
}

/// Runs `--who` to its end, printing the answer, and says how it went as an
/// exit status.
pub fn run(request: Result<Request, String>) -> i32 {
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            eprintln!("vdr --who: {error}");
            return BAD_ARGS;
        }
    };
    let url = match request.room {
        Wanted::Url(url) => url,
        Wanted::Name(name) => {
            let rooms = RecentRooms::peek();
            match choose(&rooms, &name).map(|room| crate::args::relay_url(room.link())) {
                Ok(Ok(url)) => url,
                Ok(Err(_)) => {
                    eprintln!("vdr --who: the link kept for {name:?} is not a room URL");
                    return BAD_ARGS;
                }
                Err(error) => {
                    eprintln!("vdr --who: {error}");
                    return BAD_ARGS;
                }
            }
        }
    };
    // An invite's hosts are for a join to dial when the relay is down; this
    // reads the relay alone, and they never go to it.
    let url = crate::recent::split_invite(&url, 0).link;
    if hosted(&url) {
        eprintln!(
            "vdr --who: this room is hosted by a person (its link has a door), and is not read: \
             their app would count this as a guest connecting"
        );
        return BAD_ARGS;
    }
    let Some(runtime) = crate::net::runtime::runtime() else {
        eprintln!("vdr --who: could not start the async runtime");
        return UNTOLD;
    };
    tracing::info!("reading who is in {}", crate::net::redacted(&url));
    let timing = crate::net::roster::Timing { settle: SETTLE, patience: PATIENCE, timeout: request.timeout };
    match runtime.block_on(crate::net::roster::who(url, timing)) {
        Ok(people) => {
            let out = if request.json { json(&people) } else { text(&people) };
            // A reader that went away (`| head -1`) is not a failure.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
            READ
        }
        Err(untold) => {
            eprintln!("vdr --who: {untold}");
            UNTOLD
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn without_who_the_app_starts_as_usual() {
        assert_eq!(parse(&args(&["--relay", "http://localhost:4443/team"])), None);
        assert_eq!(parse(&args(&[])), None);
    }

    #[test]
    fn a_url_a_name_json_and_a_timeout() {
        let request = parse(&args(&["--who", "http://localhost:4443/team?jwt=x", "--json", "--timeout", "2.5"]))
            .unwrap()
            .unwrap();
        assert!(matches!(request.room, Wanted::Url(ref url) if url.path() == "/team"));
        assert!(request.json);
        assert_eq!(request.timeout, Duration::from_millis(2500));

        let request = parse(&args(&["--profile", "/tmp/p", "--who", "team"])).unwrap().unwrap();
        assert_eq!(request.room, Wanted::Name("team".to_string()));
        assert!(!request.json);
        assert_eq!(request.timeout, TIMEOUT);
    }

    #[test]
    fn a_bad_command_line_is_an_error_that_never_repeats_a_token() {
        for bad in [
            &["--who"][..],
            &["--who", "--json"],
            &["--who", "team", "--relay", "http://localhost:4443/x"],
            &["--who", "team", "--who", "other"],
            &["--who", "team", "--timeout"],
            &["--who", "team", "--timeout", "0"],
            &["--who", "team", "--timeout", "soon"],
            &["--who", "team", "--timeout", "500"],
            &["--who", "team", "--profile"],
            &["--who", "ftp://host/team?jwt=secret"],
            &["--who", "   "],
        ] {
            let error = parse(&args(bad)).unwrap().expect_err(&format!("{bad:?}"));
            assert!(!error.contains("secret"), "{error}");
        }
    }

    fn rooms(links: &[&str]) -> RecentRooms {
        let mut list = RecentRooms::default();
        for (at, link) in links.iter().enumerate() {
            list.joined(&link.parse().unwrap(), at as u64);
        }
        list
    }

    #[test]
    fn a_room_behind_a_door_is_hosted_and_a_relay_room_is_not() {
        let key = "a".repeat(64);
        assert!(hosted(&format!("iroh://{key}/team?door={}", "0".repeat(32)).parse().unwrap()));
        assert!(!hosted(&format!("iroh://{key}/team").parse().unwrap()));
        assert!(!hosted(&"https://relay.example/team?jwt=x".parse().unwrap()));
    }

    #[test]
    fn a_name_picks_the_one_room_it_names() {
        let list = rooms(&["https://a.example/team?jwt=one", "https://b.example/other?jwt=two"]);
        assert_eq!(choose(&list, "team").unwrap().link(), "https://a.example/team?jwt=one");
        assert_eq!(choose(&list, "TEAM").unwrap().link(), "https://a.example/team?jwt=one");
    }

    #[test]
    fn the_same_name_on_two_relays_is_told_apart_by_host() {
        let list = rooms(&["https://a.example/team?jwt=tokA", "https://b.example:4443/team?jwt=tokB"]);
        let error = choose(&list, "team").unwrap_err();
        assert!(error.contains("team@a.example") && error.contains("team@b.example:4443"), "{error}");
        assert!(!error.contains("jwt") && !error.contains("tokA") && !error.contains("tokB"), "{error}");
        assert_eq!(choose(&list, "team@b.example:4443").unwrap().link(), "https://b.example:4443/team?jwt=tokB");
    }

    #[test]
    fn an_unknown_name_lists_the_rooms_and_no_link() {
        let list = rooms(&["https://a.example/team?jwt=secret"]);
        let error = choose(&list, "nope").unwrap_err();
        assert!(error.contains("team@a.example"), "{error}");
        assert!(!error.contains("secret") && !error.contains("https"), "{error}");
        assert!(choose(&RecentRooms::default(), "team").unwrap_err().contains("no recent rooms"));
    }

    #[test]
    fn the_room_is_read_once_quiet_and_everyone_heard() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut settle = Settle::new(SETTLE, PATIENCE);
        assert!(!settle.done(at(5000), true), "not before the session is up");
        assert!(!settle.tellable(at(5000)));
        settle.connected(at(100));
        assert!(!settle.done(at(600), true));
        assert!(settle.done(at(1100), true), "an empty room, quiet for the settle time");
        settle.changed(at(1000));
        assert!(!settle.done(at(1900), true), "someone came: the quiet starts again");
        assert!(settle.done(at(2000), true));
    }

    #[test]
    fn a_missing_presence_is_waited_for_up_to_the_patience() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut settle = Settle::new(SETTLE, PATIENCE);
        settle.connected(at(0));
        assert!(!settle.done(at(1500), false));
        assert!(settle.done(at(2500), false));
    }

    #[test]
    fn a_session_up_only_a_moment_before_the_timeout_tells_nothing() {
        let start = Instant::now();
        let mut settle = Settle::new(SETTLE, PATIENCE);
        settle.connected(start);
        assert!(!settle.tellable(start + Duration::from_millis(300)));
        assert!(settle.tellable(start + SETTLE));
    }

    fn ana() -> Person {
        Person {
            id: "b".repeat(64),
            name: Some("Ana".to_string()),
            camera: Some(true),
            mic: Some(false),
            sharing: Some(false),
            subroom: Some("Kitchen".to_string()),
            hosting: Some(true),
        }
    }

    #[test]
    fn text_is_a_count_then_a_label_a_line() {
        let mut people = vec![Person::unheard(&"a".repeat(64)), ana()];
        sort(&mut people);
        assert_eq!(text(&people), "2 people\naaaaaaaa\nAna\n");
        assert_eq!(text(&people[1..]), "1 person\nAna\n");
        assert_eq!(text(&[]), "0 people\n");
    }

    #[test]
    fn json_is_one_line_with_a_count_and_the_documented_fields() {
        let out = json(&[ana(), Person::unheard(&"a".repeat(64))]);
        assert!(out.ends_with('\n') && out.trim_end().lines().count() == 1, "{out}");
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["count"], 2);
        let first = &value["people"][0];
        assert_eq!(first["id"], "b".repeat(64));
        assert_eq!(first["name"], "Ana");
        assert_eq!(first["camera"], true);
        assert_eq!(first["mic"], false);
        assert_eq!(first["sharing"], false);
        assert_eq!(first["subroom"], "Kitchen");
        assert_eq!(first["hosting"], true);
        let unheard = &value["people"][1];
        for field in ["name", "camera", "mic", "sharing", "subroom", "hosting"] {
            assert!(unheard[field].is_null(), "{field}");
        }
        assert_eq!(json(&[]), "{\"count\":0,\"people\":[]}\n");
    }
}
