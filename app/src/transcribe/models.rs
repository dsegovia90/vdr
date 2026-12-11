//! The speech models on offer, and the rules about their files. Pure: no
//! network and no disk, so all of it is tested without either.
//!
//! **The table is the trust.** Each entry pins a file by repository
//! revision, size and SHA-256. The table ships inside the signed release, so
//! a download that matches it is the file this build was made against, from
//! wherever it came.
//!
//! **The files are a third party's conversion** (GGUF packings made for the
//! transcribe.cpp runtime), hosted on Hugging Face. [`BASE`] is the one
//! place that names the host, so a mirror replaces one constant, as long as
//! it keeps the `<repo>/resolve/<revision>/<file>` layout.
//!
//! **Ready is decided by name and length, never by hashing at launch.** A
//! model's final file name carries the start of its table hash, and the only
//! way a file gets that name is the rename after a full size and SHA-256
//! check (`fetch`). So at launch a file under that name with the table's
//! length is a verified one, and a new revision in the table (a new hash,
//! so a new name) makes the old file count as absent. What this does not
//! catch: bytes that rot on disk after the check, or someone copying a file
//! in by hand under that exact name and length. Either reaches the runtime,
//! whose load fails.

use crate::update::verify::hex32;

/// Where every model file is fetched from: `<BASE>/<repo>/resolve/<revision>/<file>`.
pub const BASE: &str = "https://huggingface.co/handy-computer";

/// One model on offer.
#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    /// Stable, used on the command line and in settings.
    pub id: &'static str,
    /// What a person reads.
    pub name: &'static str,
    /// The repository under [`BASE`].
    pub repo: &'static str,
    /// The repository's commit the file is pinned to.
    pub revision: &'static str,
    /// The file's name in the repository.
    pub file: &'static str,
    /// Exactly this many bytes.
    pub size: u64,
    pub sha256: [u8; 32],
    /// The licence's short name.
    pub licence: &'static str,
    /// The line the licence requires wherever the model is offered.
    pub attribution: &'static str,
    /// Whether the runtime gives this model's tokens a confidence, which is
    /// what tells an invented short line from a real one (`doubt.rs`). Read
    /// in the runtime's source for each: Parakeet's decoder computes one,
    /// Moonshine's writes zero for every token.
    pub confident: bool,
}

/// The models on offer, the default first.
///
/// Sizes and hashes were measured on downloads that matched the Hub's own
/// LFS hashes. The attribution lines are taken from each conversion
/// repository at the pinned revision (its `LICENSE`, `NOTICE` and
/// `README.md`); see each entry.
pub const MODELS: &[Model] = &[
    Model {
        id: "parakeet-tdt-0.6b-v2",
        name: "Parakeet TDT 0.6B v2",
        repo: "parakeet-tdt-0.6b-v2-gguf",
        revision: "58239cf6d0ecb0af921e7936c1e5e0a8dba91dbb",
        file: "parakeet-tdt-0.6b-v2-Q8_0.gguf",
        size: 729_574_912,
        sha256: hex32("f0d0e99cebb6d3b83f1f7069b82b5d3c2e39a54545b0da039cb4bafd9c4e5caa"),
        licence: "CC-BY-4.0",
        // CC BY 4.0 asks for the creator, the licence with a link, and a
        // note of modifications. Neither the licence file nor either model
        // card names a copyright holder beyond NVIDIA, so there is no
        // copyright line to copy. Creator and base model from README.md, the
        // modification from NOTICE, both in handy-computer/parakeet-tdt-0.6b-v2-gguf
        // at 58239cf6; the base model is nvidia/parakeet-tdt-0.6b-v2 at 1b149a3.
        attribution: "Parakeet TDT 0.6B v2 by NVIDIA, licensed under CC BY 4.0 \
                      (https://creativecommons.org/licenses/by/4.0/). Converted to GGUF \
                      and quantised (Q8_0) by handy-computer for transcribe.cpp; \
                      the weights were not retrained.",
        confident: true,
    },
    Model {
        id: "moonshine-streaming-small",
        name: "Moonshine Streaming Small",
        repo: "moonshine-streaming-small-gguf",
        revision: "e53f28b0cb90308390c852068b950a1aadd238b0",
        file: "moonshine-streaming-small-Q8_0.gguf",
        size: 198_506_848,
        sha256: hex32("d03670f69629b649085d0f44a63d97668b4119117cc9611a4e4ad94341713dfc"),
        licence: "MIT",
        // MIT asks for its copyright notice. The line is copied from LICENSE,
        // the modification from NOTICE, both in
        // handy-computer/moonshine-streaming-small-gguf at e53f28b0; the
        // base model is UsefulSensors/moonshine-streaming-small at 2c03650.
        attribution: "Moonshine Streaming Small. Copyright (c) 2025 Useful Sensors, Inc. \
                      (dba Moonshine AI). MIT License. Converted to GGUF and quantised \
                      (Q8_0) by handy-computer for transcribe.cpp; the weights were not \
                      retrained.",
        confident: false,
    },
];

/// The model chosen when nobody has chosen.
pub fn default_model() -> &'static Model {
    &MODELS[0]
}

pub fn by_id(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|model| model.id == id)
}

impl Model {
    pub fn url(&self) -> String {
        format!("{BASE}/{}/resolve/{}/{}", self.repo, self.revision, self.file)
    }

    /// The name a verified file has: the repository's name with the first
    /// 16 hex characters of its hash before the extension.
    pub fn final_name(&self) -> String {
        let prefix: String = self.sha256[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        match self.file.rsplit_once('.') {
            Some((stem, extension)) => format!("{stem}.{prefix}.{extension}"),
            None => format!("{}.{prefix}", self.file),
        }
    }

    /// Where the bytes collect until they have been checked.
    pub fn part_name(&self) -> String {
        format!("{}.part", self.final_name())
    }

    /// Whether a file under [`Self::final_name`] with this length (`None`
    /// when there is none) is ready to use. See the module doc for why the
    /// length is enough.
    pub fn ready(&self, length: Option<u64>) -> bool {
        length == Some(self.size)
    }

    pub fn megabytes(&self) -> u64 {
        self.size.div_ceil(1_000_000)
    }
}

/// Where a model stands, for the interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Absent,
    Downloading { done: u64, total: u64 },
    /// Downloaded and verified.
    Ready,
    /// A sentence a person can read.
    Failed(String),
}

/// How a download begins, from the length of what an earlier attempt left.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    /// Nothing usable: from the first byte.
    Fresh,
    /// Ask for the rest, from this offset.
    Resume(u64),
    /// Every byte is there: only the check is left.
    Check,
}

/// What to do with a `.part` of `length` bytes for a file of `size`.
/// Longer than the file can only be wrong, so it starts again.
pub fn start(length: u64, size: u64) -> Start {
    match length {
        0 => Start::Fresh,
        n if n < size => Start::Resume(n),
        n if n == size => Start::Check,
        _ => Start::Fresh,
    }
}

/// What the server's answer to a request means for the bytes held.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The rest, from where we asked: append.
    Rest,
    /// The whole file: drop what is held and write from the start.
    Whole,
}

/// Reads a response's status and `Content-Range` against what was asked for
/// (`from`, zero for the whole file) and the table's `size`.
///
/// A server that ignores a range sends the whole file with 200, and that is
/// a restart, not a fault. A 206 has to start exactly where we asked and
/// total exactly the table size, or the pieces would not join.
pub fn answer(status: u16, content_range: Option<&str>, from: u64, size: u64) -> Result<Answer, String> {
    match status {
        200 => Ok(Answer::Whole),
        206 if from > 0 => {
            let (start, total) = content_range.and_then(parse_content_range).ok_or("the server sent part of the file without saying which part")?;
            if start != from || total != size {
                return Err("the server sent a different part of the file than was asked for".into());
            }
            Ok(Answer::Rest)
        }
        206 => Err("the server sent part of the file when all of it was asked for".into()),
        416 => Err("the server would not continue the earlier download".into()),
        other => Err(format!("the server answered {other}")),
    }
}

/// `bytes <start>-<end>/<total>` as (start, total).
fn parse_content_range(value: &str) -> Option<(u64, u64)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end: u64 = end.trim().parse().ok()?;
    let total: u64 = total.trim().parse().ok()?;
    (start <= end && end < total).then_some((start, total))
}

/// Tenths of a percent, the finest step the interface draws.
pub fn permille(done: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    (done.min(total) as u128 * 1000 / total as u128) as u64
}

/// Lets progress through only when what is drawn changes, and at most once
/// per `every`: any wake of the page repaints the whole window, and a
/// download delivers thousands of pieces a second.
pub struct Throttle {
    every: std::time::Duration,
    last: Option<(std::time::Instant, u64)>,
}

impl Throttle {
    pub fn new(every: std::time::Duration) -> Self {
        Self { every, last: None }
    }

    pub fn pass(&mut self, now: std::time::Instant, done: u64, total: u64) -> bool {
        let step = permille(done, total);
        let due = match self.last {
            None => true,
            Some((at, last)) => step != last && (now.duration_since(at) >= self.every || step == 1000),
        };
        if due {
            self.last = Some((now, step));
        }
        due
    }
}

/// A command from the hidden command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    List,
    Fetch(&'static Model),
}

/// `--model-list` or `--model-fetch <id>`, or `None` when neither is on the
/// command line and the app should start as usual. Besides them only the
/// data folder's flags are taken, which `settings::data_dir` reads itself.
pub fn command(args: &[String]) -> Option<Result<Command, String>> {
    if !args.iter().any(|arg| arg == "--model-list" || arg == "--model-fetch") {
        return None;
    }
    Some(parse_command(args))
}

fn parse_command(args: &[String]) -> Result<Command, String> {
    let mut command = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = match arg.as_str() {
            "--model-list" => Command::List,
            "--model-fetch" => {
                let id = args.next().ok_or_else(|| format!("--model-fetch needs a model: {}", ids()))?;
                Command::Fetch(by_id(id).ok_or_else(|| format!("no model is called {id:?}; there are {}", ids()))?)
            }
            "--ephemeral" => continue,
            "--profile" => {
                args.next().ok_or("--profile needs a folder")?;
                continue;
            }
            other => return Err(format!("{other} is not taken here")),
        };
        if command.replace(next).is_some() {
            return Err("one of --model-list or --model-fetch, once".into());
        }
    }
    command.ok_or_else(|| "nothing to do".into())
}

fn ids() -> String {
    MODELS.iter().map(|model| model.id).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn the_table_is_well_formed() {
        assert_eq!(default_model().id, "parakeet-tdt-0.6b-v2");
        for (i, model) in MODELS.iter().enumerate() {
            assert_eq!(by_id(model.id), Some(model));
            assert!(MODELS[i + 1..].iter().all(|other| other.id != model.id && other.final_name() != model.final_name()));
            assert_eq!(model.revision.len(), 40, "pinned to a full commit");
            assert!(model.revision.bytes().all(|c| c.is_ascii_hexdigit()));
            assert!(model.url().starts_with("https://huggingface.co/handy-computer/"));
            assert!(model.url().ends_with(&format!("/resolve/{}/{}", model.revision, model.file)));
            assert!(model.attribution.contains(model.name) || model.attribution.contains("NVIDIA"));
            assert!(!model.attribution.contains("  "), "no gaps from the line continuations");
        }
        assert_eq!(by_id("whisper"), None);
    }

    #[test]
    fn the_final_name_carries_the_hash() {
        let model = by_id("moonshine-streaming-small").unwrap();
        assert_eq!(model.final_name(), "moonshine-streaming-small-Q8_0.d03670f69629b649.gguf");
        assert_eq!(model.part_name(), "moonshine-streaming-small-Q8_0.d03670f69629b649.gguf.part");
    }

    #[test]
    fn ready_is_the_exact_length_under_the_final_name() {
        let model = default_model();
        assert!(model.ready(Some(729_574_912)));
        assert!(!model.ready(Some(729_574_911)));
        assert!(!model.ready(Some(729_574_913)));
        assert!(!model.ready(None));
    }

    #[test]
    fn what_is_held_decides_how_to_start() {
        assert_eq!(start(0, 100), Start::Fresh);
        assert_eq!(start(40, 100), Start::Resume(40));
        assert_eq!(start(100, 100), Start::Check);
        assert_eq!(start(101, 100), Start::Fresh, "longer than the file is thrown away");
    }

    #[test]
    fn a_range_answer_must_join_where_we_asked() {
        assert_eq!(answer(200, None, 0, 100), Ok(Answer::Whole));
        assert_eq!(answer(200, None, 40, 100), Ok(Answer::Whole), "a server that ignores ranges restarts it");
        assert_eq!(answer(206, Some("bytes 40-99/100"), 40, 100), Ok(Answer::Rest));
        assert!(answer(206, Some("bytes 41-99/100"), 40, 100).is_err());
        assert!(answer(206, Some("bytes 40-99/101"), 40, 100).is_err());
        assert!(answer(206, Some("bytes 40-99/*"), 40, 100).is_err());
        assert!(answer(206, None, 40, 100).is_err());
        assert!(answer(206, Some("bytes 0-99/100"), 0, 100).is_err());
        assert!(answer(416, None, 40, 100).is_err());
        assert_eq!(answer(404, None, 0, 100), Err("the server answered 404".into()));
    }

    #[test]
    fn progress_passes_only_when_the_drawing_changes_and_not_too_often() {
        let start = Instant::now();
        let mut throttle = Throttle::new(Duration::from_millis(250));
        assert!(throttle.pass(start, 0, 1000));
        assert!(!throttle.pass(start + Duration::from_millis(300), 0, 1000), "nothing new to draw");
        assert!(!throttle.pass(start + Duration::from_millis(100), 5, 1000), "too soon");
        assert!(throttle.pass(start + Duration::from_millis(300), 5, 1000));
        assert!(throttle.pass(start + Duration::from_millis(301), 1000, 1000), "the end always shows");
        assert_eq!(permille(1, 3), 333);
        assert_eq!(permille(5, 0), 0);
        assert_eq!(permille(729_574_912, 729_574_912), 1000);
    }

    #[test]
    fn the_hidden_command_line() {
        assert_eq!(command(&args(&["--relay", "x"])), None);
        assert_eq!(command(&args(&["--model-list"])), Some(Ok(Command::List)));
        assert_eq!(
            command(&args(&["--profile", "/tmp/x", "--model-fetch", "moonshine-streaming-small"])),
            Some(Ok(Command::Fetch(by_id("moonshine-streaming-small").unwrap())))
        );
        assert_eq!(command(&args(&["--ephemeral", "--model-list"])), Some(Ok(Command::List)));
        assert!(matches!(command(&args(&["--model-fetch"])), Some(Err(_))));
        assert!(matches!(command(&args(&["--model-fetch", "nope"])), Some(Err(_))));
        assert!(matches!(command(&args(&["--model-list", "--camera-off"])), Some(Err(_))));
        assert!(matches!(command(&args(&["--model-list", "--model-list"])), Some(Err(_))));
    }
}
