//! The speech runtime: a model file in, 16 kHz mono samples to text.
//!
//! **The only file that touches `transcribe_cpp`.** It is a young 0.x crate
//! whose interface moves every few weeks, so a version change should cost
//! this file and nothing else.
//!
//! **One `Engine` per worker thread.** It is `Send` but not `Sync`: the
//! crate's `Model` is `Send + Sync`, its `Session` only `Send` (read in its
//! source). The crate also serialises every compute call of one model behind
//! a lock, so two threads sharing a model would queue rather than run side by
//! side; parallel work would need a model each.
//!
//! **The backend is the library's automatic choice**: the graphics chip
//! (Metal) on a Mac where there is one, the processor otherwise. CPU threads
//! are capped at [`MAX_THREADS`] and at half the cores: in the measurements
//! four threads were as fast as the library's default, which took about
//! seven cores, and the call itself needs the rest.
//!
//! **The processor check before loading.** ggml's x86 code is compiled for a
//! fixed set of instruction-set extensions (the floor in `.cargo/config.toml`
//! on Linux, the sys crate's own on an Intel Mac). A processor without them
//! would be killed by an illegal instruction the first time a model ran, so
//! [`Engine::load`] refuses first, with words that can be shown as they are.
//!
//! **Words to know go only to a model that takes them.** The runtime says
//! so per model (`Model::supports(Feature::Vocabulary)`); read in the sys
//! crate's source, Parakeet's transducer models say yes and its CTC ones and
//! Moonshine say no. Handed to one that does not, the runtime drops them
//! with a warning on every call, so they are never handed over there. The
//! runtime rebuilds its matcher only when the terms change, so passing the
//! same list with every phrase costs nothing (read in its source).
//!
//! **Nothing heard is ever logged here**, only sizes, timings and the
//! library's own diagnostics, which say nothing about the audio's content.
//! Of the words to know, only how many: they are the person's own, but a
//! log is attached to bug reports. (The runtime itself logs a term it
//! cannot spell, by name, once per change of the list.)

use std::path::Path;
use std::sync::Once;
use std::time::Instant;

use transcribe_cpp::{Feature, Model, ModelOptions, RunOptions, Session, SessionOptions};

/// The only sample rate the engine takes, in one channel.
pub const RATE: u32 = 16_000;

/// The most CPU threads one engine uses.
pub const MAX_THREADS: usize = 4;

/// Why the engine could not load or transcribe. `Display` is fit to show a
/// person; the technical details go to the log where they arise.
#[derive(Debug)]
pub enum EngineError {
    /// This processor lacks instructions the compiled library uses.
    TooOld,
    /// The model file could not be loaded.
    Load(transcribe_cpp::Error),
    /// The audio is longer than this model takes in one call.
    TooLong { samples: usize, max: usize },
    /// Transcription itself failed.
    Run(transcribe_cpp::Error),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::TooOld => write!(f, "this processor is too old for transcription"),
            EngineError::Load(error) => write!(f, "the speech model could not be loaded ({error})"),
            EngineError::TooLong { samples, max } => write!(
                f,
                "{:.1} s of audio is more than this model takes at once ({:.1} s)",
                *samples as f64 / RATE as f64,
                *max as f64 / RATE as f64
            ),
            EngineError::Run(error) => write!(f, "transcription failed ({error})"),
        }
    }
}

impl std::error::Error for EngineError {}

/// A loaded model and the session that runs it.
pub struct Engine {
    model: Model,
    session: Session,
    threads: i32,
    /// Whether this model takes words to know.
    takes_words: bool,
    /// How many words to know the last call was given, to log a change.
    words: usize,
}

impl Engine {
    /// Loads a model file (GGUF). Takes as long as mapping the file and
    /// setting up the backend: under a tenth of a second warm, in the
    /// measurements; a cold disk adds reading the file.
    pub fn load(path: &Path) -> Result<Engine, EngineError> {
        let missing = missing(&processor_features());
        if !missing.is_empty() {
            tracing::warn!("transcription needs the processor features {missing:?}, which this one lacks");
            return Err(EngineError::TooOld);
        }
        route_library_log();
        let model = Model::load_with(path, &ModelOptions::default()).map_err(EngineError::Load)?;
        let threads = threads(std::thread::available_parallelism().map_or(1, usize::from));
        let session = model
            .session_with(&SessionOptions { n_threads: threads, ..Default::default() })
            .map_err(EngineError::Load)?;
        tracing::info!(
            "speech model {} ({}) loaded on {}, {threads} threads",
            model.arch(),
            model.variant(),
            model.backend()
        );
        let takes_words = model.supports(Feature::Vocabulary);
        if !takes_words {
            tracing::info!("this speech model does not use words to know; they are not passed to it");
        }
        Ok(Engine { model, session, threads, takes_words, words: 0 })
    }

    /// Where it runs, as the library names it (`MTL0`, `CPU`, …).
    pub fn backend(&self) -> String {
        self.model.backend()
    }

    /// The CPU threads its session was given.
    pub fn threads(&self) -> i32 {
        self.threads
    }

    /// Whether this model takes words to know.
    pub fn takes_words(&self) -> bool {
        self.takes_words
    }

    /// The most samples one call takes, when the model has a limit
    /// (Moonshine's is 81.92 s; Parakeet has none).
    pub fn max_samples(&self) -> Option<usize> {
        let ms = self.session.limits().ok()?.effective_max_audio_ms;
        (ms > 0).then(|| (ms as u64 * RATE as u64 / 1000) as usize)
    }

    /// The text in `samples` (16 kHz, mono, -1..1), trimmed; empty when
    /// nothing was said. `words`: names and terms to spell as listed,
    /// cleaned already; ignored by a model that does not take them. Blocks
    /// for the whole computation.
    pub fn transcribe(&mut self, samples: &[f32], words: &[String]) -> Result<String, EngineError> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        if let Some(max) = self.max_samples().filter(|max| samples.len() > *max) {
            return Err(EngineError::TooLong { samples: samples.len(), max });
        }
        let options = run_options(self.takes_words, words);
        if options.vocabulary.len() != self.words {
            self.words = options.vocabulary.len();
            tracing::info!("speech model given {} words to know", self.words);
        }
        let started = Instant::now();
        let transcript = self.session.run(samples, &options).map_err(EngineError::Run)?;
        tracing::debug!(
            "transcribed {:.2} s of audio in {} ms",
            samples.len() as f64 / RATE as f64,
            started.elapsed().as_millis()
        );
        Ok(transcript.text.trim().to_string())
    }
}

/// The options for one call: the words to know only for a model that takes
/// them.
fn run_options(takes_words: bool, words: &[String]) -> RunOptions {
    let vocabulary = if takes_words { words.to_vec() } else { Vec::new() };
    RunOptions { vocabulary, ..Default::default() }
}

/// Threads for a machine with `available` cores: half of them, from one to
/// [`MAX_THREADS`].
fn threads(available: usize) -> i32 {
    (available / 2).clamp(1, MAX_THREADS) as i32
}

/// Sends the native library's diagnostics into `log`, and from there into
/// tracing (`tracing-subscriber` installs the bridge), under the target
/// `transcribe_cpp`. Left alone it prints to stderr itself. Once per process,
/// before the first model, as the library asks.
fn route_library_log() {
    static ONCE: Once = Once::new();
    ONCE.call_once(transcribe_cpp::init_logging);
}

/// The x86 extensions ggml is compiled to use on Linux: what
/// `-DGGML_NATIVE=OFF` turns on when not cross-compiling (read in ggml's
/// `CMakeLists.txt`). AVX-512 and AVX-VNNI stay off there.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn processor_features() -> Vec<(&'static str, bool)> {
    vec![
        ("sse4.2", std::arch::is_x86_feature_detected!("sse4.2")),
        ("avx", std::arch::is_x86_feature_detected!("avx")),
        ("avx2", std::arch::is_x86_feature_detected!("avx2")),
        ("fma", std::arch::is_x86_feature_detected!("fma")),
        ("f16c", std::arch::is_x86_feature_detected!("f16c")),
        ("bmi2", std::arch::is_x86_feature_detected!("bmi2")),
    ]
}

/// The floor the sys crate's build pins for an Intel Mac (read in its
/// `build.rs`): no AVX2 or FMA.
#[cfg(all(target_arch = "x86_64", target_os = "macos"))]
fn processor_features() -> Vec<(&'static str, bool)> {
    vec![
        ("sse4.2", std::arch::is_x86_feature_detected!("sse4.2")),
        ("avx", std::arch::is_x86_feature_detected!("avx")),
        ("f16c", std::arch::is_x86_feature_detected!("f16c")),
    ]
}

/// Apple Silicon: the build never tunes past the first M1, which every
/// later chip runs.
#[cfg(not(target_arch = "x86_64"))]
fn processor_features() -> Vec<(&'static str, bool)> {
    Vec::new()
}

fn missing(features: &[(&'static str, bool)]) -> Vec<&'static str> {
    features.iter().filter(|(_, present)| !present).map(|(name, _)| *name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_half_the_cores_from_one_to_four() {
        assert_eq!(threads(0), 1);
        assert_eq!(threads(1), 1);
        assert_eq!(threads(2), 1);
        assert_eq!(threads(6), 3);
        assert_eq!(threads(8), 4);
        assert_eq!(threads(64), 4);
    }

    #[test]
    fn words_go_only_to_a_model_that_takes_them() {
        let words = vec!["MoQ".to_string(), "Blitz Dom".to_string()];
        assert_eq!(run_options(true, &words).vocabulary, words);
        assert!(run_options(false, &words).vocabulary.is_empty());
        assert!(run_options(true, &[]).vocabulary.is_empty());
        // Everything else stays the library's default.
        let defaults = RunOptions::default();
        let given = run_options(true, &words);
        assert_eq!((given.language, given.prompt, given.prefix), (defaults.language, defaults.prompt, defaults.prefix));
    }

    #[test]
    fn an_engine_can_move_to_its_worker_thread() {
        fn send<T: Send>() {}
        send::<Engine>();
    }

    #[test]
    fn missing_names_only_absent_features() {
        assert!(missing(&[("avx", true), ("avx2", true)]).is_empty());
        assert_eq!(missing(&[("avx", true), ("avx2", false), ("fma", false)]), ["avx2", "fma"]);
    }

    #[test]
    fn the_machine_running_the_tests_has_what_the_build_uses() {
        // A build machine below the floor would make every test that loads
        // a model crash; this says why instead.
        assert_eq!(missing(&processor_features()), Vec::<&str>::new());
    }

    #[test]
    fn a_missing_model_file_is_an_error_not_a_crash() {
        let error = Engine::load(Path::new("/nonexistent/vdr-test-model.gguf")).err().expect("loaded nothing");
        assert!(matches!(error, EngineError::Load(_)), "{error}");
    }

    #[test]
    fn too_old_reads_as_a_sentence() {
        assert_eq!(EngineError::TooOld.to_string(), "this processor is too old for transcription");
    }

    /// Needs a model: `VDR_TEST_STT_MODEL=/path/to/model.gguf cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn a_real_model_loads_and_runs() {
        let Ok(path) = std::env::var("VDR_TEST_STT_MODEL") else {
            eprintln!("VDR_TEST_STT_MODEL is not set; nothing to load");
            return;
        };
        let mut engine = Engine::load(Path::new(&path)).expect("model loads");
        assert!(!engine.backend().is_empty());
        assert_eq!(engine.transcribe(&[], &[]).expect("empty is fine"), "");
        // Not asserted empty: Moonshine Small says "You" to one second of
        // digital zeros, though not to ten.
        let silence = vec![0.0f32; RATE as usize];
        engine.transcribe(&silence, &[]).expect("silence transcribes");
        engine.transcribe(&silence, &["MoQ".to_string()]).expect("with words to know, whether or not it takes them");
    }
}
