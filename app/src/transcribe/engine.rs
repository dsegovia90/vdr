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
//! **Nothing heard is ever logged here**, only sizes, timings and the
//! library's own diagnostics, which say nothing about the audio's content.

use std::path::Path;
use std::sync::Once;
use std::time::Instant;

use transcribe_cpp::{Model, ModelOptions, RunOptions, Session, SessionOptions};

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
        Ok(Engine { model, session, threads })
    }

    /// Where it runs, as the library names it (`MTL0`, `CPU`, …).
    pub fn backend(&self) -> String {
        self.model.backend()
    }

    /// The CPU threads its session was given.
    pub fn threads(&self) -> i32 {
        self.threads
    }

    /// The most samples one call takes, when the model has a limit
    /// (Moonshine's is 81.92 s; Parakeet has none).
    pub fn max_samples(&self) -> Option<usize> {
        let ms = self.session.limits().ok()?.effective_max_audio_ms;
        (ms > 0).then(|| (ms as u64 * RATE as u64 / 1000) as usize)
    }

    /// The text in `samples` (16 kHz, mono, -1..1), trimmed; empty when
    /// nothing was said. Blocks for the whole computation.
    pub fn transcribe(&mut self, samples: &[f32]) -> Result<String, EngineError> {
        self.transcribe_scored(samples).map(|(text, _)| text)
    }

    /// [`transcribe`](Self::transcribe), with how sure the model was of the
    /// token it was least sure of (0 to 1), when it says: the runtime gives
    /// each token a confidence, which for Parakeet comes from how spread its
    /// choice was. `None` for no tokens, or a model that gives none
    /// (Moonshine's are all zero).
    pub fn transcribe_scored(&mut self, samples: &[f32]) -> Result<(String, Option<f32>), EngineError> {
        if samples.is_empty() {
            return Ok((String::new(), None));
        }
        if let Some(max) = self.max_samples().filter(|max| samples.len() > *max) {
            return Err(EngineError::TooLong { samples: samples.len(), max });
        }
        let started = Instant::now();
        let transcript = self.session.run(samples, &RunOptions::default()).map_err(EngineError::Run)?;
        tracing::debug!(
            "transcribed {:.2} s of audio in {} ms",
            samples.len() as f64 / RATE as f64,
            started.elapsed().as_millis()
        );
        let least = super::doubt::least_sure(transcript.tokens.iter().map(|token| token.p));
        Ok((transcript.text.trim().to_string(), least))
    }
}

/// Makes quitting the app end the process there and then, before ggml's
/// Metal devices are torn down. Call it once a model has loaded, in the app
/// only.
///
/// Cmd+Q is AppKit's `terminate:`, which calls `exit` from inside the event
/// loop: nothing of ours is dropped, so a loaded model is still holding its
/// Metal buffers when ggml's list of devices is destroyed, and ggml asserts
/// that no buffer is left (`ggml_metal_rsets_free`: "you haven't deallocated
/// all Metal resources before exiting") and aborts. macOS then says the app
/// quit unexpectedly and writes a crash report, on every quit with
/// transcription on.
///
/// Exit handlers run in reverse order of registration, and **that list is a
/// function-local static, made when the first model loads** (read in
/// `ggml-metal-device.cpp`), so its destructor is registered then. A handler
/// registered at startup therefore ran after it, too late: seen. Registered
/// here, after a load, ours runs first, and `_exit` leaves the rest undone;
/// the system takes back the memory either way. Not for the command-line
/// modes, which drop their engine and keep their exit codes.
#[cfg(target_os = "macos")]
pub fn end_at_exit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    extern "C" fn end() {
        // SAFETY: `_exit` takes a status and does not return.
        unsafe { libc::_exit(0) }
    }
    ONCE.call_once(|| {
        // SAFETY: `end` is a plain function that lives for the whole process.
        if unsafe { libc::atexit(end) } != 0 {
            tracing::warn!("could not register the exit handler; quitting with a model loaded may be reported as a crash");
        }
    });
}

#[cfg(not(target_os = "macos"))]
pub fn end_at_exit() {}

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
        assert_eq!(engine.transcribe(&[]).expect("empty is fine"), "");
        // Not asserted empty: Moonshine Small says "You" to one second of
        // digital zeros, though not to ten.
        let silence = vec![0.0f32; RATE as usize];
        engine.transcribe(&silence).expect("silence transcribes");
    }
}
