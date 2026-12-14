//! The tool socket's wire format: one JSON object per line, both ways. Pure,
//! so every shape is tested without a socket.
//!
//! **A small versioned contract.** The server says `hello` with
//! [`PROTOCOL`] first. Programs are written against the description
//! of these shapes in `docs/tool-socket.md`, so a field or a message type is added,
//! never renamed or removed, and a client is told to ignore what it does
//! not know. Unknown request fields are ignored here for the same reason.
//!
//! **A bad request is an error line, never a panic**: anything a program
//! sends is read as untrusted, bounded by [`REQUEST_MAX`] before parsing.
//!
//! **Times are unambiguous**: RFC 3339 in UTC with milliseconds, and the
//! same instant as Unix milliseconds for arithmetic.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::transcribe::file::Stamp;
use crate::transcribe::worker::{Line, Post};

/// The protocol's version, said in `hello`. Raised only for a change a
/// client written against the old one would misread.
pub const PROTOCOL: u32 = 1;

/// The socket's name in the data folder.
pub const SOCKET: &str = "tools.sock";

/// The lock file beside it: held by whichever vdr serves the socket.
pub const LOCK: &str = "tools.lock";

/// The longest post, in bytes once cleaned. A screenful; a program with
/// more to say has a file to write.
pub const TEXT_MAX: usize = 8 * 1024;

/// The longest request line, in bytes: room for a post at [`TEXT_MAX`] with
/// every character escaped.
pub const REQUEST_MAX: usize = 64 * 1024;

/// How far back a follow starts when it does not say.
pub const BACK_DEFAULT: Duration = Duration::from_secs(120);

/// The furthest back a follow can start, and how long lines are kept for it.
pub const BACK_MAX: Duration = Duration::from_secs(600);

/// What a program asked.
#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    /// The lines from `back` ago, then every new one.
    Follow { back: Duration },
    /// Text to show us, cleaned, with the program's name, cleaned.
    Post { text: String, tool: Option<String> },
}

impl std::fmt::Debug for Request {
    /// Never a post's text nor its tool's name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Request::Follow { back } => f.debug_struct("Follow").field("back", back).finish(),
            Request::Post { text, .. } => f.debug_struct("Post").field("bytes", &text.len()).finish_non_exhaustive(),
        }
    }
}

/// Why a request was refused: the `error` field's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Not JSON, not an object, no `type`, or a field of the wrong kind.
    BadRequest,
    /// A `type` this version does not know.
    UnknownType,
    /// A request over [`REQUEST_MAX`] or a post over [`TEXT_MAX`].
    TooLong,
    /// A post with nothing left once cleaned.
    Empty,
    /// A post while vdr is not in a call.
    NotInCall,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::BadRequest => "bad_request",
            Code::UnknownType => "unknown_type",
            Code::TooLong => "too_long",
            Code::Empty => "empty",
            Code::NotInCall => "not_in_call",
        }
    }

    /// In words, for a person reading a script's output.
    pub fn message(self) -> String {
        match self {
            Code::BadRequest => "the request is not one JSON object with a \"type\"".to_string(),
            Code::UnknownType => "the request's \"type\" is not follow or post".to_string(),
            Code::TooLong => format!("too long: a post is at most {TEXT_MAX} bytes, a request {REQUEST_MAX}"),
            Code::Empty => "the post has no text".to_string(),
            Code::NotInCall => "vdr is not in a call".to_string(),
        }
    }
}

/// One request line, without its newline.
pub fn parse(line: &str) -> Result<Request, Code> {
    if line.len() > REQUEST_MAX {
        return Err(Code::TooLong);
    }
    let value: serde_json::Value = serde_json::from_str(line).map_err(|_| Code::BadRequest)?;
    let object = value.as_object().ok_or(Code::BadRequest)?;
    let kind = object.get("type").and_then(|kind| kind.as_str()).ok_or(Code::BadRequest)?;
    match kind {
        "follow" => {
            let back = match object.get("back_ms") {
                None | Some(serde_json::Value::Null) => BACK_DEFAULT,
                Some(value) => {
                    let ms = value.as_f64().filter(|ms| ms.is_finite() && *ms >= 0.0).ok_or(Code::BadRequest)?;
                    Duration::from_secs_f64((ms / 1000.0).min(BACK_MAX.as_secs_f64()))
                }
            };
            Ok(Request::Follow { back })
        }
        "post" => {
            let text = object.get("text").and_then(|text| text.as_str()).ok_or(Code::BadRequest)?;
            let tool = match object.get("as") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(tool)) => crate::name::clean(tool),
                Some(_) => return Err(Code::BadRequest),
            };
            let text = clean_text(text);
            if text.is_empty() {
                return Err(Code::Empty);
            }
            if text.len() > TEXT_MAX {
                return Err(Code::TooLong);
            }
            Ok(Request::Post { text, tool })
        }
        _ => Err(Code::UnknownType),
    }
}

/// A post's text made fit to show: line breaks as `\n`, a tab as a space,
/// every other control character and the direction overrides (which could
/// make it read backwards, or reorder what follows) gone, and no blank
/// space at either end.
pub fn clean_text(raw: &str) -> String {
    let unified = raw.replace("\r\n", "\n").replace('\r', "\n");
    let kept: String = unified
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|&c| (c == '\n' || !c.is_control()) && !crate::name::is_direction_override(c))
        .collect();
    kept.trim().to_string()
}

/// Milliseconds since the Unix epoch, negative before it.
pub fn unix_ms(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_millis() as i64,
        Err(before) => -(before.duration().as_millis() as i64),
    }
}

/// `at` as RFC 3339 in UTC, to the millisecond: `2026-12-11T21:03:31.250Z`.
pub fn rfc3339(at: SystemTime) -> String {
    let ms = unix_ms(at);
    let stamp = Stamp::utc(ms.div_euclid(1000));
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        stamp.year,
        stamp.month,
        stamp.day,
        stamp.hour,
        stamp.minute,
        stamp.second,
        ms.rem_euclid(1000)
    )
}

/// Serialises a message; its fields are strings, numbers, booleans and
/// nulls, so this cannot fail.
fn to_line<T: Serialize>(message: &T) -> String {
    serde_json::to_string(message).unwrap_or_else(|_| "{}".to_string())
}

/// What the server says first.
pub fn hello() -> String {
    #[derive(Serialize)]
    struct Hello {
        r#type: &'static str,
        protocol: u32,
        version: &'static str,
    }
    to_line(&Hello { r#type: "hello", protocol: PROTOCOL, version: env!("CARGO_PKG_VERSION") })
}

/// Something someone said.
pub fn line(line: &Line) -> String {
    #[derive(Serialize)]
    struct Said<'a> {
        r#type: &'static str,
        started: String,
        started_ms: i64,
        length_ms: u64,
        id: &'a str,
        own: bool,
        name: Option<&'a str>,
        label: String,
        text: &'a str,
    }
    to_line(&Said {
        r#type: "line",
        started: rfc3339(line.started),
        started_ms: unix_ms(line.started),
        length_ms: line.length.as_millis() as u64,
        id: &line.id,
        own: line.own,
        name: line.name.as_deref(),
        label: crate::transcript::speaker(line),
        text: &line.text,
    })
}

/// A program's post, as followers see it: a type of its own, so a program
/// can ignore what it posted and never trigger on itself.
pub fn post(post: &Post) -> String {
    #[derive(Serialize)]
    struct Posted<'a> {
        r#type: &'static str,
        at: String,
        at_ms: i64,
        tool: Option<&'a str>,
        text: &'a str,
    }
    to_line(&Posted { r#type: "post", at: rfc3339(post.at), at_ms: unix_ms(post.at), tool: post.tool.as_deref(), text: &post.text })
}

/// Said once a follow's backlog has been sent: what comes after is new.
pub fn caught_up() -> String {
    r#"{"type":"caught_up"}"#.to_string()
}

/// A post accepted.
pub fn ok() -> String {
    r#"{"type":"ok"}"#.to_string()
}

/// A request refused.
pub fn error(code: Code) -> String {
    #[derive(Serialize)]
    struct Refused {
        r#type: &'static str,
        error: &'static str,
        message: String,
    }
    to_line(&Refused { r#type: "error", error: code.as_str(), message: code.message() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    #[test]
    fn a_follow_says_how_far_back_or_takes_the_default() {
        assert_eq!(parse(r#"{"type":"follow"}"#), Ok(Request::Follow { back: BACK_DEFAULT }));
        assert_eq!(parse(r#"{"type":"follow","back_ms":null}"#), Ok(Request::Follow { back: BACK_DEFAULT }));
        assert_eq!(parse(r#"{"type":"follow","back_ms":30000}"#), Ok(Request::Follow { back: Duration::from_secs(30) }));
        assert_eq!(parse(r#"{"type":"follow","back_ms":0}"#), Ok(Request::Follow { back: Duration::ZERO }));
        assert_eq!(parse(r#"{"type":"follow","back_ms":1e12}"#), Ok(Request::Follow { back: BACK_MAX }), "clamped");
        for bad in [r#"{"type":"follow","back_ms":-1}"#, r#"{"type":"follow","back_ms":"2m"}"#] {
            assert_eq!(parse(bad), Err(Code::BadRequest), "{bad}");
        }
    }

    #[test]
    fn unknown_fields_are_ignored() {
        assert_eq!(
            parse(r#"{"type":"follow","back_ms":1000,"since":"later","x":[1]}"#),
            Ok(Request::Follow { back: Duration::from_secs(1) })
        );
        assert_eq!(
            parse(r#"{"type":"post","text":"hi","colour":"red"}"#),
            Ok(Request::Post { text: "hi".to_string(), tool: None })
        );
    }

    #[test]
    fn a_post_is_cleaned_and_its_tool_named_as_a_name_is() {
        assert_eq!(
            parse(r#"{"type":"post","text":"  one\r\ntwo\tthree\u0007\u202e \n","as":" kepler\nbot "}"#),
            Ok(Request::Post { text: "one\ntwo three".to_string(), tool: Some("kepler bot".to_string()) })
        );
        assert_eq!(parse(r#"{"type":"post","text":"x","as":"\u0001"}"#), Ok(Request::Post { text: "x".to_string(), tool: None }));
        assert_eq!(parse(r#"{"type":"post","text":" \n\t "}"#), Err(Code::Empty));
        assert_eq!(parse(r#"{"type":"post"}"#), Err(Code::BadRequest));
        assert_eq!(parse(r#"{"type":"post","text":5}"#), Err(Code::BadRequest));
        assert_eq!(parse(r#"{"type":"post","text":"x","as":5}"#), Err(Code::BadRequest));
    }

    #[test]
    fn a_post_is_capped_after_cleaning() {
        let fits = format!(r#"{{"type":"post","text":"{}"}}"#, "a".repeat(TEXT_MAX));
        assert!(parse(&fits).is_ok());
        let over = format!(r#"{{"type":"post","text":"{}"}}"#, "a".repeat(TEXT_MAX + 1));
        assert_eq!(parse(&over), Err(Code::TooLong));
        // Controls that cleaning removes do not count against it.
        let padded = format!(r#"{{"type":"post","text":"{}{}"}}"#, "a".repeat(TEXT_MAX), "\\u0007".repeat(100));
        assert!(parse(&padded).is_ok());
        assert_eq!(parse(&" ".repeat(REQUEST_MAX + 1)), Err(Code::TooLong));
    }

    #[test]
    fn what_is_not_a_request_is_an_error() {
        for bad in ["", "not json", "[1,2]", "\"follow\"", r#"{"follow":true}"#, r#"{"type":5}"#] {
            assert_eq!(parse(bad), Err(Code::BadRequest), "{bad:?}");
        }
        assert_eq!(parse(r#"{"type":"subscribe"}"#), Err(Code::UnknownType));
    }

    #[test]
    fn newlines_survive_cleaning_and_nothing_else_unseen_does() {
        assert_eq!(clean_text("a\r\rb"), "a\n\nb");
        assert_eq!(clean_text("\u{1b}[31mred\u{7f}"), "[31mred");
        assert_eq!(clean_text("\u{2066}x\u{2069}\u{200f}"), "x");
        assert_eq!(clean_text("\n\nkeep\n\n  inner  \n"), "keep\n\n  inner");
    }

    #[test]
    fn times_in_utc_to_the_millisecond() {
        assert_eq!(rfc3339(at(0)), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(at(1_796_393_007_250)), "2026-12-04T14:03:27.250Z");
        assert_eq!(rfc3339(at(1_709_164_800_001)), "2024-02-29T00:00:00.001Z");
        assert_eq!(rfc3339(UNIX_EPOCH - Duration::from_millis(1)), "1969-12-31T23:59:59.999Z");
        assert_eq!(unix_ms(at(1_796_393_007_250)), 1_796_393_007_250);
    }

    #[test]
    fn the_messages_shapes() {
        let said_hello: serde_json::Value = serde_json::from_str(&hello()).unwrap();
        assert_eq!(said_hello["type"], "hello");
        assert_eq!(said_hello["protocol"], PROTOCOL);
        assert_eq!(said_hello["version"], env!("CARGO_PKG_VERSION"));

        let said = Line {
            started: at(1_796_393_007_250),
            length: Duration::from_millis(2140),
            id: "a".repeat(64),
            own: false,
            name: None,
            text: "shall we \"start\"".to_string(),
        };
        assert_eq!(
            line(&said),
            format!(
                r#"{{"type":"line","started":"2026-12-04T14:03:27.250Z","started_ms":1796393007250,"length_ms":2140,"id":"{}","own":false,"name":null,"label":"aaaaaaaa","text":"shall we \"start\""}}"#,
                "a".repeat(64)
            )
        );
        let ours = Line { own: true, name: Some("Bo".to_string()), ..said };
        let ours: serde_json::Value = serde_json::from_str(&line(&ours)).unwrap();
        assert_eq!((ours["own"].as_bool(), ours["name"].as_str(), ours["label"].as_str()), (Some(true), Some("Bo"), Some("Bo")));

        let posted = Post { at: at(1_796_393_007_250), tool: Some("kepler".to_string()), text: "one\ntwo".to_string() };
        assert_eq!(
            post(&posted),
            r#"{"type":"post","at":"2026-12-04T14:03:27.250Z","at_ms":1796393007250,"tool":"kepler","text":"one\ntwo"}"#
        );
        assert_eq!(caught_up(), r#"{"type":"caught_up"}"#);
        assert_eq!(ok(), r#"{"type":"ok"}"#);
        assert_eq!(
            error(Code::NotInCall),
            r#"{"type":"error","error":"not_in_call","message":"vdr is not in a call"}"#
        );
        let multi = Line { started: at(0), length: Duration::ZERO, id: String::new(), own: false, name: None, text: "a\nb".to_string() };
        for message in [hello(), line(&multi), post(&posted), error(Code::TooLong)] {
            assert!(!message.contains('\n'), "one line each: {message}");
        }
    }

    #[test]
    fn a_request_shown_for_debugging_holds_no_text_and_no_tool() {
        let request = parse(r#"{"type":"post","text":"the secret plan","as":"kepler"}"#).unwrap();
        let shown = format!("{request:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("kepler"), "{shown}");
    }
}
