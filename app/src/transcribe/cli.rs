//! `vdr --transcribe-file <wav> --transcribe-model <gguf>`: the text of a
//! recording, printed, and the process ends.
//!
//! A test path, not a feature: it runs the speech engine with no window,
//! camera, microphone, speaker or call, so the runtime can be checked on a
//! machine (or in a script) where none of those can be opened. Read before
//! anything else, like `--who`, and for the same reasons: a bad argument
//! fails with an exit code, and the app's log file, which a running call may
//! be writing, is never opened or rotated. It is not in `--help`, since the
//! app's own parser never sees it.
//!
//! **16 kHz WAV only** (16-bit PCM or 32-bit float, any channel count, mixed
//! to mono), read here rather than with a WAV crate: it is sixty lines, and
//! anything else converts with ffmpeg. The engine takes only 16 kHz mono,
//! and resampling here would test a resampler the app does not use.
//!
//! The text goes to stdout, one line on how it ran to stderr. The text is
//! never logged.

use std::path::PathBuf;
use std::time::Instant;

use super::engine::{Engine, RATE};

/// Exit status: the file was transcribed (perhaps to nothing).
pub const DONE: i32 = 0;
/// Exit status: the file or the model could not be read, or the run failed.
pub const FAILED: i32 = 1;
/// Exit status: the command line was not one this mode takes.
pub const BAD_ARGS: i32 = 2;

/// What was asked.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub file: PathBuf,
    pub model: PathBuf,
}

/// The command line in this mode, or `None` when neither of its flags is on
/// it and the app should start as usual.
pub fn parse(args: &[String]) -> Option<Result<Request, String>> {
    if !args.iter().any(|arg| arg == "--transcribe-file" || arg == "--transcribe-model") {
        return None;
    }
    Some(parse_request(args))
}

fn parse_request(args: &[String]) -> Result<Request, String> {
    let mut file = None;
    let mut model = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let slot = match arg.as_str() {
            "--transcribe-file" => &mut file,
            "--transcribe-model" => &mut model,
            other => return Err(format!("--transcribe-file does not take {other}")),
        };
        let value = args.next().filter(|v| !v.starts_with("--")).ok_or(format!("{arg} needs a path"))?;
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err(format!("{arg} is given twice"));
        }
    }
    Ok(Request {
        file: file.ok_or("--transcribe-file needs a WAV file: --transcribe-file <wav>")?,
        model: model.ok_or("--transcribe-file needs a model: --transcribe-model <gguf>")?,
    })
}

/// Logs to stderr only, errors unless `RUST_LOG` says otherwise.
pub fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("error"));
    tracing_subscriber::fmt().with_writer(std::io::stderr).with_env_filter(filter).init();
}

/// Runs the request to its end and says how it went as an exit status.
pub fn run(request: Result<Request, String>) -> i32 {
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            eprintln!("vdr --transcribe-file: {error}");
            return BAD_ARGS;
        }
    };
    let samples = match std::fs::read(&request.file).map_err(|e| e.to_string()).and_then(|bytes| read_wav(&bytes)) {
        Ok(samples) => samples,
        Err(error) => {
            eprintln!("vdr --transcribe-file: {}: {error}", request.file.display());
            return FAILED;
        }
    };
    let loading = Instant::now();
    let mut engine = match Engine::load(&request.model) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("vdr --transcribe-file: {error}");
            return FAILED;
        }
    };
    let loaded = loading.elapsed();
    let running = Instant::now();
    match engine.transcribe(&samples, &[]) {
        Ok(text) => {
            let ran = running.elapsed();
            println!("{text}");
            let audio = samples.len() as f64 / RATE as f64;
            eprintln!(
                "{} on {}, {} threads: load {} ms, {audio:.2} s of audio in {} ms ({:.0}x real time)",
                request.model.file_name().unwrap_or_default().to_string_lossy(),
                engine.backend(),
                engine.threads(),
                loaded.as_millis(),
                ran.as_millis(),
                audio / ran.as_secs_f64().max(1e-6),
            );
            DONE
        }
        Err(error) => {
            eprintln!("vdr --transcribe-file: {error}");
            FAILED
        }
    }
}

/// The samples of a 16 kHz WAV file, mixed to mono.
fn read_wav(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut format = None;
    let mut rest = &bytes[12..];
    while rest.len() >= 8 {
        let id = &rest[0..4];
        let size = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
        let body = rest.get(8..8 + size).ok_or("the file ends inside a chunk")?;
        match id {
            b"fmt " => format = Some(Format::read(body)?),
            b"data" => {
                let format = format.ok_or("the data comes before its format")?;
                return format.samples(body);
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        rest = rest.get(8 + size + size % 2..).unwrap_or(&[]);
    }
    Err("no audio data in the file".into())
}

#[derive(Clone, Copy)]
struct Format {
    float: bool,
    channels: usize,
}

impl Format {
    fn read(body: &[u8]) -> Result<Format, String> {
        if body.len() < 16 {
            return Err("a format chunk too short to read".into());
        }
        let word = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
        let mut tag = word(0);
        // WAVE_FORMAT_EXTENSIBLE: the real tag opens the sub-format GUID.
        if tag == 0xFFFE && body.len() >= 26 {
            tag = word(24);
        }
        let channels = word(2) as usize;
        let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
        let bits = word(14);
        if rate != RATE {
            return Err(format!(
                "{rate} Hz; this takes 16 kHz only (ffmpeg -i in -ar 16000 -ac 1 -c:a pcm_s16le out.wav)"
            ));
        }
        if channels == 0 {
            return Err("no channels".into());
        }
        match (tag, bits) {
            (1, 16) => Ok(Format { float: false, channels }),
            (3, 32) => Ok(Format { float: true, channels }),
            _ => Err(format!("format {tag} at {bits} bits; this takes 16-bit PCM or 32-bit float")),
        }
    }

    fn samples(self, data: &[u8]) -> Result<Vec<f32>, String> {
        let width = if self.float { 4 } else { 2 };
        let frame = width * self.channels;
        Ok(data
            .chunks_exact(frame)
            .map(|frame| {
                let sum: f32 = frame
                    .chunks_exact(width)
                    .map(|s| match self.float {
                        true => f32::from_le_bytes(s.try_into().unwrap()),
                        false => i16::from_le_bytes(s.try_into().unwrap()) as f32 / 32768.0,
                    })
                    .sum();
                sum / self.channels as f32
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    /// A WAV file: format tag, channels, rate, bits, an optional extra chunk
    /// before the format, and the data's bytes.
    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, extra: Option<&[u8]>, data: &[u8]) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WAVE".to_vec();
        if let Some(extra) = extra {
            out.extend_from_slice(b"LIST");
            out.extend_from_slice(&(extra.len() as u32).to_le_bytes());
            out.extend_from_slice(extra);
            if extra.len() % 2 == 1 {
                out.push(0);
            }
        }
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        let block = channels * bits / 8;
        out.extend_from_slice(&(rate * block as u32).to_le_bytes());
        out.extend_from_slice(&block.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn the_app_starts_as_usual_without_these_flags() {
        assert_eq!(parse(&args("--ephemeral --who team")), None);
    }

    #[test]
    fn both_paths_are_needed_once_each() {
        assert_eq!(
            parse(&args("--transcribe-file a.wav --transcribe-model m.gguf")),
            Some(Ok(Request { file: "a.wav".into(), model: "m.gguf".into() }))
        );
        assert!(matches!(parse(&args("--transcribe-file a.wav")), Some(Err(_))));
        assert!(matches!(parse(&args("--transcribe-model m.gguf")), Some(Err(_))));
        assert!(matches!(parse(&args("--transcribe-file --transcribe-model m.gguf")), Some(Err(_))));
        assert!(matches!(
            parse(&args("--transcribe-file a.wav --transcribe-file b.wav --transcribe-model m")),
            Some(Err(_))
        ));
        assert!(matches!(parse(&args("--transcribe-file a.wav --transcribe-model m --relay x")), Some(Err(_))));
    }

    #[test]
    fn pcm_mono_is_read_as_it_is() {
        let data: Vec<u8> = [0i16, 16384, -32768].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(read_wav(&wav(1, 1, 16_000, 16, None, &data)).unwrap(), [0.0, 0.5, -1.0]);
    }

    #[test]
    fn float_stereo_is_mixed_to_mono_past_other_chunks() {
        let data: Vec<u8> = [0.5f32, 0.25, -1.0, 1.0].iter().flat_map(|s| s.to_le_bytes()).collect();
        // An odd-length chunk before the format, so its padding byte counts.
        let samples = read_wav(&wav(3, 2, 16_000, 32, Some(b"odd"), &data)).unwrap();
        assert_eq!(samples, [0.375, 0.0]);
    }

    #[test]
    fn other_rates_and_formats_are_refused() {
        assert!(read_wav(&wav(1, 1, 48_000, 16, None, &[0, 0])).unwrap_err().contains("16 kHz"));
        assert!(read_wav(&wav(1, 1, 16_000, 24, None, &[0, 0, 0])).is_err());
        assert!(read_wav(&wav(1, 0, 16_000, 16, None, &[])).is_err());
    }

    #[test]
    fn broken_files_are_errors() {
        assert!(read_wav(b"not a wav").is_err());
        let mut cut = wav(1, 1, 16_000, 16, None, &[0; 8]);
        cut.truncate(cut.len() - 3);
        assert!(read_wav(&cut).unwrap_err().contains("ends inside"));
        assert!(read_wav(b"RIFF\0\0\0\0WAVE").is_err());
    }
}
