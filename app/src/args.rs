//! Everything the command line can say, parsed once.
//!
//! **A public key, not a ticket.** iroh's own examples pass a `LiveTicket`,
//! which is a serialized endpoint id *plus* its current direct socket
//! addresses and relay url. Nothing here needs those: `EndpointId` implements
//! `Into<EndpointAddr>` with an empty address list, and an address-less dial is
//! resolved by the address lookup the `N0` endpoint preset already installs --
//! it publishes our addresses to n0's pkarr/DNS service on bind, and resolves
//! the peer's the same way, with the relay as the fallback path.
//!
//! The cost of the leaner form, stated plainly: a bare key is only dialable
//! while that lookup service is reachable. A ticket carries the addresses
//! inline and so also works on a LAN with no internet at all. If offline
//! testing ever matters, that is the reason to add addresses back -- not
//! anything about the key itself.
//!
//! ```sh
//! vdr                                     # idle: shows your key, waits for you
//! vdr --secret <hex> --listen             # prints its endpoint id and waits
//! vdr --secret <hex> --dial <peer-id>     # dials it
//! vdr --relay http://localhost:4443/room  # joins a room on a relay
//! vdr --host team                         # hosts room team; the invite goes to stdout
//! vdr --loopback                         # no network; the codec round trip
//! vdr --camera facetime                   # picks a camera by name
//! vdr --listen --camera-off               # starts with video off
//! vdr --test-pattern                      # generated video in place of the camera; opens no camera
//! vdr --quality high                      # 720p rung; low | mid | high, mid by default
//! vdr --encoder software                  # auto | hardware | software, auto by default
//! vdr --ephemeral                         # a throwaway key and data folder
//! vdr --encode-width 1920                 # encode at capture size, for A/B tests
//! vdr --stats alice.jsonl                 # one line of measurements a second
//! vdr --no-catchup                        # measure audio sync, never speed it up
//! vdr --loopback --audio-stall 800        # hold audio back once, to make a backlog
//! vdr --ephemeral --no-audio              # opens neither microphone nor speaker
//! vdr --keep-mic-open                     # muting keeps the microphone open and sends nothing, for testing
//! vdr --ephemeral --name guest            # a display name for this run only
//! vdr --profile /tmp/vdr-a                # a test instance's own lasting folder and key
//! vdr --move-calls                       # follow the call when someone moves it
//! vdr --move-call relay                   # move the call as the join starts: relay or a host's id
//! vdr --bounce 30                         # move it round the relay and the hosts every 30 s (10 at least)
//! vdr --show-routes                       # border hosts' videos, brighter while they carry the call
//! vdr --no-spare-route                    # no spare offer beside the one in use (--spare-route: one)
//! vdr --no-announced-backups              # use only backup relays from a link, none others announce (--announced-backups: both)
//! vdr --fake-web 100,50                   # the Topology tab's room map draws a made-up room of 100 people, 50 relays
//! vdr --fake-web 12,1,2                   # ... of 12 people, 1 relay and 2 backup relays
//! vdr --who team --json                   # who is in a room, printed, then exit; no window (see `who`)
//! vdr --transcribe-file a.wav --transcribe-model m.gguf  # a recording's text, printed, then exit; no window (see `transcribe::cli`)
//! vdr --ephemeral --transcribe m.gguf     # transcribe the call from the start, for testing: a model id (downloaded) or a .gguf file
//! vdr --profile /tmp/p --transcribe m.gguf --tools  # and serve the transcript to programs, for testing (see `tools`)
//! vdr --follow --profile /tmp/p           # that instance's transcript as JSON lines; no window (see `tools::cli`)
//! vdr --post 'hello' --as kepler --profile /tmp/p  # text shown only in that instance's transcript; no window
//! ```
//!
//! `--who` is read by `crate::who`, and `--follow` and `--post` by
//! `crate::tools::cli`, before this parser and before logging
//! starts: it is a different program sharing the binary, whose bad
//! arguments must fail with an exit code rather than a log line, and which
//! must not open the app's log file.
//!
//! **The command line is not going away.** In-app key entry is a second
//! way in, not a replacement: driving two instances from a script is how the
//! network path gets tested, and a headless session has no other way to do it.
//!
//! **The endpoint id is stable across launches on its own now**, because the
//! secret is kept in a file beside the settings — a key someone wrote down last
//! week still dials. `--secret` overrides that file, and `--ephemeral` skips it
//! for a throwaway key.
//!
//! Two instances on one machine therefore need one of those two, or they are
//! literally the same endpoint. `--ephemeral` is the easy one.
//!
//! `--camera` is for pointing two instances on one machine at different
//! devices, so it is obvious on screen which window is which. macOS does let
//! several processes open the same camera at once, so this is convenience, not
//! necessity. It matches on the device's name rather than its position, for
//! the reason task 17 gives -- enumeration order is not stable across launches,
//! so an index would select a different camera on different runs.
//!
//! `--relay` joins a **room**: every participant connects to the same relay
//! and the URL's path names the room, because the relay roots each session at
//! the path it connected with. Three schemes, all handled by moq-tokio's
//! client:
//!
//! - `http://host:port/room` -- a local dev relay. The client fetches and pins
//!   the relay's `/certificate.sha256`, so a self-signed certificate needs no
//!   flags. For testing only: that fetch is itself unauthenticated.
//! - `https://host/room` -- a relay with a real certificate.
//! - `iroh://<relay-endpoint-id>/room` -- a relay with iroh enabled, dialled by
//!   key the same way a peer is.
//!
//! `--host <room>` makes this app the room's meeting place, with no relay:
//! members dial it with `--relay iroh://<our id>/<room>?door=<secret>`, the
//! invite it prints to stdout at start. See `net::door`.

use std::sync::OnceLock;

use iroh::EndpointId;

/// Who this instance is trying to reach.
#[derive(Clone, Debug, PartialEq)]
pub enum Peering {
    /// No decision yet: bind an endpoint, show our key, and wait for the user
    /// to dial someone or choose to wait for a call. The default, so the app can
    /// be started without the command line.
    Idle,
    /// No peer: the second tile shows our own camera round-tripped through the
    /// codec instead. See [`super::loopback`].
    ///
    /// Was the default before in-app connecting. Kept behind `--loopback`
    /// because it is the diagnostic that tells a broken pipeline apart from a
    /// broken connection.
    Loopback,
    /// Wait for someone to dial us.
    Listen,
    /// Dial this peer by public key.
    Dial(EndpointId),
    /// Join the room this relay URL names, alongside everyone else in it.
    ///
    /// A second mode beside `Listen`/`Dial`, not a replacement: a 1:1 call
    /// still goes direct, which needs nothing running anywhere. Merging the two
    /// (switching topology as a call grows) is not done yet.
    Join(url::Url),
    /// Host this room: accept its members directly, on one origin they all
    /// share, behind a door made fresh for the attempt.
    ///
    /// Only the room's name travels here; the door is made by the call, so the
    /// secret never sits in [`Args`], which is cached for the life of the
    /// process and printable with `{:?}`.
    Host(String),
}

/// Reads a relay URL, or says why it is not one.
///
/// Shared by `--relay` and the connect field so the two cannot disagree about
/// what counts.
pub fn relay_url(text: &str) -> Result<url::Url, String> {
    let url: url::Url = text.parse().map_err(|error| format!("{error}"))?;
    match url.scheme() {
        "http" | "https" | "iroh" => Ok(url),
        other => Err(format!("a relay url is http, https or iroh, not {other}")),
    }
}

/// How big we encode, as a rung rather than a number.
///
/// Named by height, because that is what "360p" means and because it keeps a
/// 4:3 camera sensible: a tier caps the lines and the width follows whatever
/// the camera's aspect is.
///
/// **A ceiling, never a target.** The scaler takes integer factors only, so a
/// capture that cannot divide onto a rung exactly lands under it rather than
/// over. The two captures that actually happen both divide cleanly onto the
/// lower two rungs -- 1080/3 and 720/2 are both 360 -- which is why the default
/// is the one rung everybody can hit exactly.
///
/// It is also not a floor: rate control can only move the encoder *down* from
/// the bitrate it opened at, so a poor link still spends less than its tier.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Quality {
    /// 180 lines: 320x180 from a 16:9 camera, about 86 kbps.
    ///
    /// 180 rather than 270 for one reason worth writing down: 270 divides
    /// cleanly out of 1080p but not out of 720p, so it would be the one rung
    /// that meant something different on each platform.
    Low,
    /// 360 lines, the default: 640x360, about 346 kbps.
    #[default]
    Mid,
    /// 720 lines: 1280x720, about 1.4 Mbps.
    ///
    /// **The one rung that is not the same everywhere.** 1080/720 is 1.5 and
    /// the scaler takes integer factors, so a camera that hands us 1080p --
    /// which is every macOS camera, whatever resolution is requested of it --
    /// lands at 960x540 here. Fixing that means the capture honouring the size
    /// we ask for, not a resampler.
    High,
}

impl Quality {
    /// The tallest frame this tier encodes.
    pub fn height(self) -> u32 {
        match self {
            Self::Low => 180,
            Self::Mid => 360,
            Self::High => 720,
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.to_lowercase().as_str() {
            "low" => Some(Self::Low),
            "mid" | "medium" => Some(Self::Mid),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

impl std::fmt::Display for Quality {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Low => "low",
            Self::Mid => "mid",
            Self::High => "high",
        };
        f.write_str(name)
    }
}

/// Which video encoder to use. `auto` is right for nearly everyone; the other
/// two exist to compare CPU on one machine, and to rule a driver out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum EncoderChoice {
    /// Hardware where the machine has it (VideoToolbox, VA-API, NVENC),
    /// otherwise software.
    #[default]
    Auto,
    /// Hardware or nothing: a call fails rather than quietly using the CPU.
    Hardware,
    /// openh264 on the CPU, even where hardware exists.
    Software,
}

impl EncoderChoice {
    fn parse(value: &str) -> Option<Self> {
        match value.to_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "hardware" | "hw" => Some(Self::Hardware),
            "software" | "sw" => Some(Self::Software),
            _ => None,
        }
    }
}

/// Everything this app takes from the command line.
#[derive(Clone, Debug, PartialEq)]
pub struct Args {
    /// Who to connect to, if anyone.
    pub peering: Peering,
    /// Case-insensitive substring of the camera to start on.
    pub camera: Option<String>,
    /// Start with the camera switched off (`--camera-off`), as if the toggle
    /// had been pressed before anything opened. The scriptable way to place a
    /// call with no video on a machine that has a working camera.
    pub camera_off: bool,
    /// Generated frames in place of the camera (`--test-pattern`): a moving
    /// picture with a frame counter, fed in where a camera's frames are, so
    /// the encoder, rate control, publishing and the local tile run as with
    /// a camera. No camera is enumerated or opened. Combines with
    /// `--camera-off`, which starts it switched off.
    pub test_pattern: bool,
    /// Which rung the encoder runs at. Everyone defaults to the same one.
    pub quality: Quality,
    /// Hardware, software, or whichever this machine has (`--encoder`).
    pub encoder: EncoderChoice,
    /// Start with a throwaway key instead of the saved one.
    ///
    /// The identity is normally persisted, so our key is an address that keeps
    /// working. Two instances on one machine would then be the *same* endpoint,
    /// which is the project's own test loop — so the second one runs with this.
    pub ephemeral: bool,
    /// Widest the encoder may run, overriding the tier.
    ///
    /// For comparing sizes on a real link, which is the only place the
    /// difference shows: locally there is nothing to run out of, so every size
    /// looks fine. The bitrate follows the size, so this moves both.
    pub encode_width: Option<u32>,
    /// Where to append the once-a-second measurements (JSON lines), for the
    /// `call-report` tool. Off unless asked for.
    pub stats: Option<std::path::PathBuf>,
    /// Measure a peer's audio sync but never speed it up (`--no-catchup`).
    /// For hearing the difference in one call, and a way out if it misbehaves.
    pub no_catchup: bool,
    /// Loopback only: once, ten seconds in, stop reading decoded audio for
    /// this long, so it queues and lands as a burst (`--audio-stall <ms>`).
    /// Reproduces a network stall's backlog on one machine.
    pub audio_stall: Option<std::time::Duration>,
    /// Open neither the microphone nor the speaker (`--no-audio`). For running
    /// several test instances on one machine without touching the audio of
    /// the person at it: each would otherwise take the microphone and play
    /// the others through the speakers.
    pub no_audio: bool,
    /// What this run calls itself, without saving it (`--name <name>`). Test
    /// instances start from empty settings, so their tiles show an id each;
    /// a name says which window is which.
    pub name: Option<String>,
    /// Host the rooms joined in this run, as the Topology tab's switch does,
    /// without saving it (`--host-rooms`). An `--ephemeral` instance starts
    /// from empty settings and nobody is there to click the switch, so a
    /// scripted test has no other way to be a host.
    pub host_rooms: bool,
    /// Follow and say where the call is moved, as the Topology tab's
    /// switch does, without saving it (`--move-calls`; implied by the two below).
    pub move_calls: bool,
    /// Move the call as a join starts (`--move-call relay|<host id>`):
    /// `Some(None)` is the relay.
    pub move_call: Option<Option<String>>,
    /// Move the call round the relay and every host this often
    /// (`--bounce <secs>`), so a scripted run can judge moves from logs.
    pub bounce: Option<std::time::Duration>,
    /// Border the videos of people who could host, brighter while they
    /// carry the call, as the Topology tab's switch does, without saving it
    /// (`--show-routes`). For looking at a scripted
    /// run; the routes are logged whether or not this is on.
    pub show_routes: bool,
    /// Keep a spare offer of our media on a second session, or not, for
    /// this run, without saving it (`--spare-route`, `--no-spare-route`).
    /// `None` leaves it to the setting, which is on by default; a scripted
    /// run compares the two.
    pub spare_route: Option<bool>,
    /// Draw a made-up room on the Topology tab's map in place of the real
    /// one (`--fake-web <people>,<relays>[,<backups>]`): for looking at a
    /// big room without gathering a hundred people. Changes nothing else.
    pub fake_web: Option<(usize, usize, usize)>,
    /// Transcribe from the start, for testing (`--transcribe <model id or
    /// .gguf path>`); a model id must be downloaded already. The setting
    /// that does this for people is not here yet.
    pub transcribe: Option<String>,
    /// Serve the transcript to programs on this computer from the start,
    /// for testing (`--tools`), as the Experimental tab's switch does,
    /// without saving it, until that switch is touched.
    pub tools: bool,
    /// Keep the microphone open while muted from the start, for testing
    /// (`--keep-mic-open`), as the Profile tab's switch does, without saving
    /// it, until that switch is touched.
    pub keep_mic_open: bool,
    /// Use the backup relays others in the room announce, or not, for this
    /// run, without saving it (`--announced-backups`,
    /// `--no-announced-backups`). `None` leaves it to the setting, which is
    /// on by default. Backups from a link are used either way.
    pub announced_backups: Option<bool>,
}

impl Args {
    /// Parses the command line once, and installs `--secret` in the
    /// environment.
    ///
    /// `--secret` is forwarded into `IROH_SECRET` rather than parsed here, and
    /// `net::call` reads it back when it builds the endpoint. That keeps one
    /// code path for the key -- the env var keeps working on its own, and there
    /// is no second place for the two to disagree.
    ///
    /// Bad input is reported and then ignored: a mistyped key should leave a
    /// video app running in loopback with a line in the log, not refuse to
    /// start.
    ///
    /// Cached, because both the camera component and the network path read it
    /// and neither should be the one that owns it.
    pub fn get() -> &'static Self {
        static ARGS: OnceLock<Args> = OnceLock::new();
        ARGS.get_or_init(Self::parse)
    }

    fn parse() -> Self {
        Self::from_args(std::env::args().skip(1))
    }

    /// The parse itself, apart from the process's arguments so a test can
    /// give it some.
    fn from_args(args: impl IntoIterator<Item = String>) -> Self {
        let mut args = args.into_iter();
        let mut peering = Peering::Idle;
        let mut camera = None;
        let mut camera_off = false;
        let mut test_pattern = false;
        let mut quality = Quality::default();
        let mut encoder = EncoderChoice::default();
        let mut ephemeral = false;
        let mut encode_width = None;
        let mut stats = None;
        let mut no_catchup = false;
        let mut audio_stall = None;
        let mut no_audio = false;
        let mut name = None;
        let mut host_rooms = false;
        let mut move_calls = false;
        let mut move_call = None;
        let mut bounce = None;
        let mut show_routes = false;
        let mut spare_route = None;
        let mut fake_web = None;
        let mut transcribe = None;
        let mut tools = false;
        let mut keep_mic_open = false;
        let mut announced_backups = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--listen" => peering = Peering::Listen,
                "--loopback" => peering = Peering::Loopback,
                "--ephemeral" => ephemeral = true,
                "--dial" => match args.next().as_deref().map(str::parse::<EndpointId>) {
                    Some(Ok(peer)) => peering = Peering::Dial(peer),
                    Some(Err(error)) => tracing::error!("--dial is not an endpoint id: {error}"),
                    None => tracing::error!("--dial needs an endpoint id"),
                },
                "--relay" => match args.next().as_deref().map(relay_url) {
                    Some(Ok(url)) => peering = Peering::Join(url),
                    Some(Err(error)) => tracing::error!("--relay is not a relay url: {error}"),
                    None => tracing::error!("--relay needs a url"),
                },
                "--host" => match args.next().as_deref().map(crate::net::door::room_name) {
                    Some(Ok(room)) => peering = Peering::Host(room),
                    Some(Err(error)) => tracing::error!("--host: {error}"),
                    None => tracing::error!("--host needs a room name"),
                },
                "--secret" => match args.next() {
                    // Read back by `net::call` on the call thread, which has
                    // not started yet -- this runs before the first render.
                    Some(secret) => std::env::set_var("IROH_SECRET", secret),
                    None => tracing::error!("--secret needs a hex-encoded key"),
                },
                "--camera" => match args.next() {
                    Some(wanted) => camera = Some(wanted.to_lowercase()),
                    None => tracing::error!("--camera needs part of a device name"),
                },
                "--camera-off" => camera_off = true,
                "--test-pattern" => test_pattern = true,
                "--quality" => match args.next().as_deref().map(Quality::parse) {
                    Some(Some(chosen)) => quality = chosen,
                    Some(None) => tracing::error!("--quality is one of low, mid, high"),
                    None => tracing::error!("--quality needs a level"),
                },
                "--encoder" => match args.next().as_deref().map(EncoderChoice::parse) {
                    Some(Some(chosen)) => encoder = chosen,
                    Some(None) => tracing::error!("--encoder is one of auto, hardware, software"),
                    None => tracing::error!("--encoder needs a choice"),
                },
                "--encode-width" => match args.next().as_deref().map(str::parse::<u32>) {
                    Some(Ok(width)) if width >= 2 => encode_width = Some(width),
                    Some(Ok(width)) => tracing::error!("--encode-width {width} is too small"),
                    Some(Err(error)) => tracing::error!("--encode-width is not a number: {error}"),
                    None => tracing::error!("--encode-width needs a pixel count"),
                },
                "--stats" => match args.next() {
                    Some(path) => stats = Some(std::path::PathBuf::from(path)),
                    None => tracing::error!("--stats needs a file path"),
                },
                "--no-catchup" => no_catchup = true,
                "--no-audio" => no_audio = true,
                "--name" => match args.next() {
                    Some(wanted) => name = Some(wanted),
                    None => tracing::error!("--name needs a name"),
                },
                "--host-rooms" => host_rooms = true,
                "--move-calls" => move_calls = true,
                "--move-call" => match args.next().as_deref().map(crate::net::moves::parse_target) {
                    Some(Ok(to)) => {
                        move_calls = true;
                        move_call = Some(to);
                    }
                    Some(Err(error)) => tracing::error!("--move-call {error}"),
                    None => tracing::error!("--move-call needs relay or a host's endpoint id"),
                },
                "--bounce" => {
                    let secs = args.next().as_deref().map(str::parse::<u64>);
                    if !matches!(secs, Some(Ok(_))) {
                        tracing::error!("--bounce needs a number of seconds; bouncing every {}s", crate::net::moves::BOUNCE_DEFAULT.as_secs());
                    }
                    move_calls = true;
                    bounce = Some(crate::net::moves::bounce_every(secs.and_then(Result::ok)));
                }
                "--show-routes" => show_routes = true,
                "--spare-route" => spare_route = Some(true),
                "--no-spare-route" => spare_route = Some(false),
                "--fake-web" => match args.next().as_deref().map(fake_web_counts) {
                    Some(Ok(counts)) => fake_web = Some(counts),
                    Some(Err(error)) => tracing::error!("--fake-web {error}"),
                    None => tracing::error!("--fake-web needs <people>,<relays>[,<backups>], e.g. 100,50 or 12,1,2"),
                },
                // Read by `settings::data_dir` from the raw arguments, since
                // the log opens before this parser runs; only skipped here.
                "--profile" => {
                    if args.next().is_none() {
                        tracing::error!("--profile needs a folder; this run uses a throwaway one");
                    }
                }
                "--tools" => tools = true,
                "--keep-mic-open" => keep_mic_open = true,
                "--announced-backups" => announced_backups = Some(true),
                "--no-announced-backups" => announced_backups = Some(false),
                "--transcribe" => match args.next() {
                    Some(value) => transcribe = Some(value),
                    None => tracing::error!("--transcribe needs a model id or a .gguf file"),
                },
                "--audio-stall" => match args.next().as_deref().map(str::parse::<u64>) {
                    Some(Ok(ms)) => audio_stall = Some(std::time::Duration::from_millis(ms)),
                    Some(Err(error)) => tracing::error!("--audio-stall is not a number: {error}"),
                    None => tracing::error!("--audio-stall needs a duration in ms"),
                },
                other => tracing::warn!("ignoring unknown argument {other}"),
            }
        }
        Self {
            peering,
            camera,
            camera_off,
            test_pattern,
            quality,
            encoder,
            ephemeral,
            encode_width,
            stats,
            no_catchup,
            audio_stall,
            no_audio,
            name,
            host_rooms,
            move_calls,
            move_call,
            bounce,
            show_routes,
            spare_route,
            fake_web,
            transcribe,
            tools,
            keep_mic_open,
            announced_backups,
        }
    }
}

/// The most `--fake-web` draws of each, which is what the map is laid out
/// for; more would only test the layout's last resort.
const FAKE_PEOPLE_MAX: usize = 500;
const FAKE_RELAYS_MAX: usize = 100;
/// As many backups as a room keeps, which is as many as the map draws.
const FAKE_BACKUPS_MAX: usize = crate::net::web::BACKUPS_DRAWN;

/// `--fake-web`'s value: `<people>,<relays>[,<backups>]`, at least one
/// person (us), no backups unless said.
fn fake_web_counts(text: &str) -> Result<(usize, usize, usize), String> {
    let shape = || format!("{text:?} is not <people>,<relays>[,<backups>]");
    let mut counts = text.split(',');
    let (Some(people), Some(relays)) = (counts.next(), counts.next()) else { return Err(shape()) };
    let backups = counts.next();
    if counts.next().is_some() {
        return Err(shape());
    }
    let people: usize = people.trim().parse().map_err(|_| format!("{people:?} is not a number of people"))?;
    let relays: usize = relays.trim().parse().map_err(|_| format!("{relays:?} is not a number of relays"))?;
    let backups: usize = match backups {
        Some(backups) => backups.trim().parse().map_err(|_| format!("{backups:?} is not a number of backup relays"))?,
        None => 0,
    };
    if people == 0 {
        return Err("needs at least one person: you".to_string());
    }
    if people > FAKE_PEOPLE_MAX || relays > FAKE_RELAYS_MAX || backups > FAKE_BACKUPS_MAX {
        return Err(format!("draws at most {FAKE_PEOPLE_MAX} people, {FAKE_RELAYS_MAX} relays and {FAKE_BACKUPS_MAX} backup relays"));
    }
    Ok((people, relays, backups))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_url_is_one_of_three_schemes() {
        for ok in [
            "http://localhost:4443/room",
            "https://relay.example.com/room",
            "iroh://abc/room",
        ] {
            assert!(relay_url(ok).is_ok(), "{ok} should be a relay url");
        }
        for bad in ["ftp://host/room", "not a url", "localhost:4443/room"] {
            assert!(relay_url(bad).is_err(), "{bad} should not be a relay url");
        }
    }

    #[test]
    fn keeping_the_microphone_open_is_a_flag_off_by_default() {
        let args = |list: &[&str]| Args::from_args(list.iter().map(|arg| arg.to_string()));
        assert!(!args(&[]).keep_mic_open);
        assert!(!args(&["--no-audio"]).keep_mic_open);
        let on = args(&["--keep-mic-open", "--no-audio"]);
        assert!(on.keep_mic_open);
        assert!(on.no_audio, "and the flags after it are still read");
    }

    #[test]
    fn announced_backups_are_left_to_the_setting_unless_a_flag_says() {
        let args = |list: &[&str]| Args::from_args(list.iter().map(|arg| arg.to_string()));
        assert_eq!(args(&[]).announced_backups, None);
        assert_eq!(args(&["--announced-backups"]).announced_backups, Some(true));
        let off = args(&["--no-announced-backups", "--no-audio"]);
        assert_eq!(off.announced_backups, Some(false));
        assert!(off.no_audio, "and the flags after it are still read");
    }

    #[test]
    fn fake_web_is_two_counts_and_maybe_backups() {
        assert_eq!(fake_web_counts("100,50"), Ok((100, 50, 0)));
        assert_eq!(fake_web_counts("1, 0"), Ok((1, 0, 0)));
        assert_eq!(fake_web_counts("12,1,2"), Ok((12, 1, 2)));
        assert_eq!(fake_web_counts("3,1, 4"), Ok((3, 1, 4)));
        for bad in ["x,1", "1", "1,", ",1", "0,3", "-1,2", "501,1", "1,101", "1,2,5", "1,2,x", "1,2,", "1,2,3,4"] {
            assert!(fake_web_counts(bad).is_err(), "{bad}");
        }
    }
}
