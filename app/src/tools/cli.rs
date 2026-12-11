//! `vdr --follow` and `vdr --post`: the tool socket from a shell, without a
//! window. Like `vdr --who`, read in `main` before logging starts, so they
//! never open, rotate or write the app's log, open no device and write no
//! settings; they only connect to the socket a running vdr serves.
//!
//! **Which vdr is the data folder's**: the real one, or `--profile <dir>`'s,
//! read by `settings::data_dir` from the raw arguments as for the app.
//! `--ephemeral` is refused: an ephemeral run's folder is named by its own
//! process id, so no other process can find it.
//!
//! The command line and the durations are pure and tested here; `run` is
//! the blocking client, with no async runtime.

use std::io::{BufRead as _, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use super::wire;

/// Exit status: done.
pub const DONE: i32 = 0;
/// Exit status: no vdr serving the socket, or it went away.
pub const NO_VDR: i32 = 1;
/// Exit status: the command line was not one these modes take.
pub const BAD_ARGS: i32 = 2;
/// Exit status: vdr refused the post, saying why.
pub const REFUSED: i32 = 3;

/// Where a post's text comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum Text {
    Given(String),
    /// `-`: read standard input.
    Stdin,
}

/// What was asked.
#[derive(Clone, PartialEq, Eq)]
pub enum Command {
    Follow { back: Duration },
    Post { text: Text, tool: Option<String> },
}

impl std::fmt::Debug for Command {
    /// Never a post's text nor its tool's name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::Follow { back } => f.debug_struct("Follow").field("back", back).finish(),
            Command::Post { text: Text::Stdin, .. } => f.write_str("Post { stdin, .. }"),
            Command::Post { text: Text::Given(text), .. } => {
                f.debug_struct("Post").field("bytes", &text.len()).finish_non_exhaustive()
            }
        }
    }
}

/// The command line in one of these modes, or `None` when neither
/// `--follow` nor `--post` is on it and something else should run.
pub fn parse(args: &[String]) -> Option<Result<Command, String>> {
    if !args.iter().any(|arg| arg == "--follow" || arg == "--post") {
        return None;
    }
    Some(parse_command(args))
}

fn parse_command(args: &[String]) -> Result<Command, String> {
    let mut follow = false;
    let mut back = None;
    let mut text = None;
    let mut tool = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--follow" => follow = true,
            "--back" => {
                let value = args.next().ok_or("--back needs a duration: 90, 90s, 2m or 1m30s")?;
                back = Some(duration(value)?);
            }
            "--post" => {
                let value = args.next().ok_or("--post needs the text, or - to read it from standard input")?;
                if text.is_some() {
                    return Err("--post takes one text".to_string());
                }
                text = Some(if value == "-" { Text::Stdin } else { Text::Given(value.clone()) });
            }
            "--as" => {
                let value = args.next().ok_or("--as needs a name")?;
                tool = Some(value.clone());
            }
            // Read by `settings::data_dir` from the raw arguments.
            "--profile" => {
                args.next().ok_or("--profile needs a folder")?;
            }
            "--ephemeral" => {
                return Err("an --ephemeral vdr's folder is its own; start the vdr to reach with --profile <dir>, and pass the same --profile here".to_string());
            }
            other => return Err(format!("does not take {other}")),
        }
    }
    match (follow, text) {
        (true, Some(_)) => Err("--follow and --post are two commands; give one".to_string()),
        (true, None) if tool.is_some() => Err("--as goes with --post".to_string()),
        (true, None) => Ok(Command::Follow { back: back.unwrap_or(wire::BACK_DEFAULT) }),
        (false, Some(_)) if back.is_some() => Err("--back goes with --follow".to_string()),
        (false, Some(text)) => Ok(Command::Post { text, tool }),
        (false, None) => Err("--post needs the text, or - to read it from standard input".to_string()),
    }
}

/// `90` and `90s` are seconds, `2m` minutes, `1m30s` both; at most
/// [`wire::BACK_MAX`].
pub fn duration(text: &str) -> Result<Duration, String> {
    let bad = || format!("--back {text:?} is not a duration: 90, 90s, 2m or 1m30s");
    let text = text.trim();
    if text.is_empty() {
        return Err(bad());
    }
    let mut total = 0u64;
    let mut digits = String::new();
    let mut units = 0;
    for c in text.chars() {
        match c {
            '0'..='9' => digits.push(c),
            'm' | 's' => {
                let n: u64 = digits.parse().map_err(|_| bad())?;
                digits.clear();
                // Minutes before seconds, each at most once.
                let (expected, scale) = if c == 'm' { (0, 60) } else { (1, 1) };
                if units > expected {
                    return Err(bad());
                }
                units = expected + 1;
                total = total.saturating_add(n.saturating_mul(scale));
            }
            _ => return Err(bad()),
        }
    }
    if !digits.is_empty() {
        if units > 0 {
            return Err(bad());
        }
        total = digits.parse().map_err(|_| bad())?;
    }
    let back = Duration::from_secs(total);
    if back > wire::BACK_MAX {
        return Err(format!("--back is at most {} minutes", wire::BACK_MAX.as_secs() / 60));
    }
    Ok(back)
}

/// A failure, as an exit status and what to say.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

impl Failure {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// Runs the command to its end and says how it went as an exit status.
pub fn run(command: Result<Command, String>) -> i32 {
    let name = match &command {
        Ok(Command::Follow { .. }) => "vdr --follow",
        _ => "vdr --post",
    };
    let command = match command {
        Ok(command) => command,
        Err(error) => {
            eprintln!("vdr: {error}");
            return BAD_ARGS;
        }
    };
    let Some(dir) = crate::settings::data_dir() else {
        eprintln!("{name}: there is no data folder on this system");
        return NO_VDR;
    };
    let socket = dir.join(wire::SOCKET);
    let mut stdout = std::io::stdout();
    let mut stdin = std::io::stdin();
    match run_at(command, &socket, &mut stdout, &mut stdin) {
        Ok(()) => DONE,
        Err(failure) => {
            eprintln!("{name}: {}", failure.message);
            failure.code
        }
    }
}

/// The client: connects to `socket`, asks, and copies what a follow is sent
/// to `out` line by line, or reads a post's answer.
pub fn run_at(command: Command, socket: &Path, out: &mut dyn Write, stdin: &mut dyn Read) -> Result<(), Failure> {
    // Read before connecting, so a long paste does not hold the connection
    // past vdr's wait for the request.
    let request = match &command {
        Command::Follow { back } => serde_json::json!({"type": "follow", "back_ms": back.as_millis() as u64}),
        Command::Post { text, tool } => {
            let text = match text {
                Text::Given(text) => text.clone(),
                Text::Stdin => read_text(stdin)?,
            };
            if text.len() > wire::TEXT_MAX {
                return Err(Failure::new(BAD_ARGS, format!("the text is over {} bytes", wire::TEXT_MAX)));
            }
            serde_json::json!({"type": "post", "text": text, "as": tool})
        }
    };
    let stream = UnixStream::connect(socket).map_err(|error| {
        let folder = socket.parent().map(|dir| dir.display().to_string()).unwrap_or_default();
        match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => Failure::new(
                NO_VDR,
                format!("no vdr serves the transcript for {folder}: is \"Let programs read the transcript\" on, and transcription running?"),
            ),
            _ => Failure::new(NO_VDR, format!("could not reach vdr's socket in {folder}: {error}")),
        }
    })?;
    let mut writer = stream.try_clone().map_err(|error| Failure::new(NO_VDR, error.to_string()))?;
    let mut lines = BufReader::new(stream).lines();
    let gone = || Failure::new(NO_VDR, "vdr closed the connection");
    let hello = lines.next().ok_or_else(gone)?.map_err(|_| gone())?;
    let mut line = serde_json::to_string(&request).unwrap_or_default();
    line.push('\n');
    writer.write_all(line.as_bytes()).map_err(|_| gone())?;
    match command {
        Command::Follow { .. } => {
            // Everything as sent, hello included: the same lines a program
            // reading the socket gets.
            for line in std::iter::once(Ok(hello)).chain(lines) {
                let line = line.map_err(|_| gone())?;
                let written = writeln!(out, "{line}").and_then(|()| out.flush());
                if written.is_err() {
                    // Whoever read the output went away (`| head`): done.
                    return Ok(());
                }
            }
            Err(gone())
        }
        Command::Post { .. } => {
            let answer = lines.next().ok_or_else(gone)?.map_err(|_| gone())?;
            answer_of(&answer)
        }
    }
}

/// A post's answer: ok, or the refusal's words.
fn answer_of(answer: &str) -> Result<(), Failure> {
    let value: serde_json::Value =
        serde_json::from_str(answer).map_err(|_| Failure::new(NO_VDR, "vdr's answer was not understood"))?;
    match value["type"].as_str() {
        Some("ok") => Ok(()),
        Some("error") => Err(Failure::new(
            REFUSED,
            value["message"].as_str().or(value["error"].as_str()).unwrap_or("refused").to_string(),
        )),
        _ => Err(Failure::new(NO_VDR, "vdr's answer was not understood")),
    }
}

/// Standard input, at most a little over the limit, as text.
fn read_text(stdin: &mut dyn Read) -> Result<String, Failure> {
    let mut bytes = Vec::new();
    stdin
        .take(wire::TEXT_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Failure::new(BAD_ARGS, format!("could not read standard input: {error}")))?;
    String::from_utf8(bytes).map_err(|_| Failure::new(BAD_ARGS, "standard input is not UTF-8 text"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    fn parsed(list: &[&str]) -> Result<Command, String> {
        parse(&args(list)).expect("one of ours")
    }

    #[test]
    fn without_follow_or_post_something_else_runs() {
        assert_eq!(parse(&args(&["--who", "team"])), None);
        assert_eq!(parse(&args(&["--profile", "/tmp/p", "--tools"])), None);
    }

    #[test]
    fn follow_with_or_without_back() {
        assert_eq!(parsed(&["--follow"]), Ok(Command::Follow { back: wire::BACK_DEFAULT }));
        assert_eq!(parsed(&["--follow", "--back", "90s", "--profile", "/tmp/p"]), Ok(Command::Follow { back: Duration::from_secs(90) }));
        assert_eq!(parsed(&["--profile", "/tmp/p", "--back", "0", "--follow"]), Ok(Command::Follow { back: Duration::ZERO }));
    }

    #[test]
    fn post_given_or_from_stdin_with_a_name() {
        assert_eq!(parsed(&["--post", "hello"]), Ok(Command::Post { text: Text::Given("hello".to_string()), tool: None }));
        assert_eq!(
            parsed(&["--post", "-", "--as", "kepler"]),
            Ok(Command::Post { text: Text::Stdin, tool: Some("kepler".to_string()) })
        );
    }

    #[test]
    fn bad_command_lines_say_why() {
        for bad in [
            &["--follow", "--post", "x"][..],
            &["--follow", "--as", "k"],
            &["--post", "x", "--back", "2m"],
            &["--post"],
            &["--follow", "--back"],
            &["--follow", "--back", "soon"],
            &["--follow", "--back", "11m"],
            &["--follow", "--ephemeral"],
            &["--follow", "--json"],
            &["--post", "a", "--post", "b"],
            &["--follow", "--profile"],
        ] {
            assert!(parsed(bad).is_err(), "{bad:?}");
        }
        assert!(parsed(&["--follow", "--ephemeral"]).unwrap_err().contains("--profile"));
    }

    #[test]
    fn durations() {
        assert_eq!(duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(duration("1m30s"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("10m"), Ok(wire::BACK_MAX));
        assert_eq!(duration(" 0 "), Ok(Duration::ZERO));
        for bad in ["", "m", "s", "2h", "1.5m", "30s1m", "1m1m", "1m30", "-5", "601", "99999999999999999999"] {
            assert!(duration(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_post_shown_for_debugging_holds_no_text_and_no_tool() {
        let shown = format!("{:?}", parsed(&["--post", "the secret plan", "--as", "kepler"]).unwrap());
        assert!(!shown.contains("secret") && !shown.contains("kepler"), "{shown}");
    }

    #[test]
    fn answers() {
        assert_eq!(answer_of(r#"{"type":"ok","later":1}"#), Ok(()));
        assert_eq!(
            answer_of(r#"{"type":"error","error":"not_in_call","message":"vdr is not in a call"}"#),
            Err(Failure::new(REFUSED, "vdr is not in a call"))
        );
        assert_eq!(answer_of("nonsense").unwrap_err().code, NO_VDR);
    }

    #[test]
    fn nobody_serving_is_said_plainly() {
        let missing = std::env::temp_dir().join(format!("vdr-no-such-{}", std::process::id())).join(wire::SOCKET);
        let failure = run_at(Command::Follow { back: Duration::ZERO }, &missing, &mut Vec::new(), &mut std::io::empty()).unwrap_err();
        assert_eq!(failure.code, NO_VDR);
        assert!(failure.message.contains("no vdr serves"), "{}", failure.message);
    }

    #[test]
    fn too_much_on_stdin_is_refused_before_connecting() {
        let mut long = std::io::Cursor::new(vec![b'a'; wire::TEXT_MAX + 1]);
        let failure = run_at(
            Command::Post { text: Text::Stdin, tool: None },
            Path::new("/nonexistent/tools.sock"),
            &mut Vec::new(),
            &mut long,
        )
        .unwrap_err();
        assert_eq!(failure.code, BAD_ARGS);
    }
}
