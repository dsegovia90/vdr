//! Sharing a screen: a display or a window, captured, encoded, and published as
//! a second broadcast beside the camera.
//!
//! **Its own broadcast, `<id>/screen.hang`, never a track in the camera's.** A
//! screen is a second source from one person, and receivers tell the two apart
//! by path before they open anything (`call::sharer_of`).
//!
//! **Its own thread.** A capture stream is `!Send` on macOS (it keeps the
//! ScreenCaptureKit session alive), and encoding is synchronous, so the whole
//! share runs on a thread of its own under `runtime().block_on`, as the
//! microphone does. Inside the camera's encode loop it would never be polled:
//! that loop does not yield while frames arrive.
//!
//! **Not moq-video's `publish_capture`.** That releases the source whenever no
//! one is subscribed and opens it again on demand, which is a second open per
//! share (and on Wayland, a bet that the portal restores the grant without a
//! second picker). It also has no keyframe for a rejoining session. The loop
//! here keeps the source open for exactly as long as the person shares, and
//! cuts keyframes by the wall clock (see [`KEYFRAME_EVERY`]).

#[allow(unused_imports)]
use super::fresh::{EncodeAll as _, PublishAll as _};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

use super::adapt;
use super::call::{Keyframes, SCREEN_PRIORITY, payload_bytes, screen_path, video_track};
use crate::camera::{FrameSlot, from_decoded};
use super::metrics::{Metrics, PeerStats};
use super::runtime::runtime;

/// What to share. Ours, so the interface never names a moq type.
#[derive(Clone, Debug, PartialEq)]
pub enum ShareSource {
    /// A whole display; `None` is the main one, or on Wayland whatever the
    /// system's own picker is given.
    Display(Option<String>),
    /// One window, by the id the listing gave it.
    Window(String),
}

impl ShareSource {
    /// A stable string for a menu row's value: the kind and the id.
    pub fn key(&self) -> String {
        match self {
            Self::Display(None) => "display".to_string(),
            Self::Display(Some(id)) => format!("display:{id}"),
            Self::Window(id) => format!("window:{id}"),
        }
    }

    /// The source as moq-video names it, everywhere but Wayland's portal
    /// (see [`Grant::source`]). On Linux a display is X11's, XWayland's
    /// included; moq-video refuses one on Wayland.
    fn capture(&self) -> moq_video::capture::Source {
        match self {
            Self::Display(id) => moq_video::capture::Source::Display(id.clone().map(moq_video::capture::DisplaySelection::new).unwrap_or_default()),
            Self::Window(id) => moq_video::capture::Source::Window(id.clone()),
        }
    }
}

/// Whether a share of `source` goes through the desktop portal's picker
/// rather than X11. Only the display with no id, which is all a Wayland
/// session is offered (there is no list, see [`lists_sources`]), and only on
/// Wayland with the portal built in. Wayland is told apart by
/// `WAYLAND_DISPLAY`, the test moq-video's X11 capture uses to refuse a
/// display: anything it would capture by X11 still goes there.
#[cfg_attr(not(all(target_os = "linux", feature = "wayland-share")), allow(dead_code))]
fn through_portal(source: &ShareSource, wayland: bool, portal: bool) -> bool {
    portal && wayland && *source == ShareSource::Display(None)
}

/// The screen a share was granted by the system's picker, held for that one
/// share. Only Wayland's portal grants one; elsewhere this holds nothing.
///
/// **One per share, never one per process.** moq-video keeps the portal's
/// restore token on the selection a capture is opened with, and an open with
/// a token restores that screen without the picker. So a reopen of the same
/// screen mid-share (a resize, a renegotiation) passes the share's own grant
/// and is not asked again, while anything a person asks for (Share, Change
/// screen) starts from an empty one and gets the picker: a second share must
/// never be handed the first one's screen unasked. Nothing is kept past the
/// share or saved between runs.
#[derive(Clone, Default)]
struct Grant {
    #[cfg(all(target_os = "linux", feature = "wayland-share"))]
    selection: Option<moq_video::capture::portal::Selection>,
}

impl Grant {
    /// The grant to open with: an empty one when a person asked, so the
    /// picker comes up, else this one, so the portal may restore its screen.
    fn for_opening(&self, opening: Opening) -> Self {
        if opening.asks_afresh() {
            Self::default()
        } else {
            self.clone()
        }
    }

    /// The source to capture `source` from, taking this grant's selection
    /// for the portal (made on the first open).
    fn source(&mut self, source: &ShareSource) -> moq_video::capture::Source {
        self.source_on(source, std::env::var_os("WAYLAND_DISPLAY").is_some())
    }

    /// [`source`](Self::source), told whether this is a Wayland session.
    #[cfg_attr(not(all(target_os = "linux", feature = "wayland-share")), allow(unused_variables))]
    fn source_on(&mut self, source: &ShareSource, wayland: bool) -> moq_video::capture::Source {
        #[cfg(all(target_os = "linux", feature = "wayland-share"))]
        if through_portal(source, wayland, true) {
            use moq_video::capture::portal::{Kind, Selection};
            let selection = self.selection.get_or_insert_with(|| Selection::new(Kind::Screen));
            return moq_video::capture::Source::Portal(selection.clone());
        }
        source.capture()
    }
}

/// What we want to share, `None` for nothing: written by the bar, served by
/// each call attempt, and set back to `None` by a share that ends by itself.
///
/// A watch, not a queue: only the latest wish matters, and every attempt needs
/// to read it.
///
/// **Numbered.** Every change the bar makes, to the wish or to its quality,
/// bumps a generation after the value is written, so a reader polling from
/// another thread can tell a value read before a click from one read after
/// it: read [`generation`](Self::generation) first, then [`get`](Self::get),
/// and the value is at least that new.
#[derive(Clone)]
pub struct ShareWish {
    wish: Arc<watch::Sender<Option<ShareSource>>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
    /// What we are sharing, as our own share card shows it: frames from the
    /// capture, before encoding, scaled down. Cleared when a share ends.
    preview: FrameSlot,
    /// How much upload the running share may spend. Read on every frame, so
    /// the sharer's button reaches the share at once; set back to Standard
    /// whenever a share starts (see [`next_turn`]).
    quality: QualityChoice,
    /// Bumped by each press of Change screen. The running share puts the
    /// system's picker up again and swaps to what is picked, keeping the
    /// screen it has until then (see [`pump`]).
    switches: Arc<watch::Sender<u64>>,
}

impl ShareWish {
    pub fn new() -> Self {
        Self {
            wish: Arc::new(watch::Sender::new(None)),
            generation: Arc::default(),
            preview: FrameSlot::default(),
            quality: QualityChoice::default(),
            switches: Arc::new(watch::Sender::new(0)),
        }
    }

    /// Asks the running share to let the person pick another screen with the
    /// system's picker, without stopping what it shares meanwhile. Nothing
    /// happens if no share runs, or while a pick is already up.
    pub fn switch(&self) {
        self.switches.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Where a call attempt's shares hear of [`switch`](Self::switch).
    pub(super) fn switches(&self) -> watch::Receiver<u64> {
        self.switches.subscribe()
    }

    /// The running share's quality, as last chosen.
    pub fn quality(&self) -> ShareQuality {
        self.quality.get()
    }

    /// Changes the running share's quality. It lasts only for that share: the
    /// next one starts at Standard whatever this says.
    ///
    /// Numbered like a change of wish, so the button's poll can tell a value
    /// read before the press from one read after it.
    pub fn set_quality(&self, quality: ShareQuality) {
        self.quality.set(quality);
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The choice itself, for a call attempt's shares to read.
    pub(super) fn quality_choice(&self) -> QualityChoice {
        self.quality.clone()
    }

    /// Our own share's preview frames, for its card.
    pub fn preview(&self) -> FrameSlot {
        self.preview.clone()
    }

    /// What we currently want shared.
    pub fn get(&self) -> Option<ShareSource> {
        self.wish.borrow().clone()
    }

    /// How many times the wish has changed.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Asks for `source` to be shared, replacing any share; `None` stops.
    pub fn set(&self, source: Option<ShareSource>) {
        self.wish.send_replace(source);
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Back to `None` if the wish is still `source`: a share that ended by
    /// itself, where a newer pick must stand.
    fn clear_if(&self, source: &ShareSource) {
        let cleared = self.wish.send_if_modified(|wish| {
            let same = wish.as_ref() == Some(source);
            if same {
                *wish = None;
            }
            same
        });
        if cleared {
            self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl PartialEq for ShareWish {
    /// Identity, never contents -- see `audio::Controls` for why.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.wish, &other.wish)
    }
}

/// One entry in the share menu.
#[derive(Clone, Debug, PartialEq)]
pub struct ShareOption {
    pub source: ShareSource,
    pub label: String,
}

/// Displays and windows to offer, or an empty list where the system picks.
///
/// **Blocking**, and it runs the runtime itself: call it from a thread of your
/// own, never the interface's or one of the runtime's. On macOS listing needs
/// the screen-recording grant, so the first call can put up the system's
/// permission alert -- which is why the bar calls this when its menu is first
/// opened, not when a call starts.
pub fn sources() -> (Vec<ShareOption>, Vec<ShareOption>) {
    if !lists() {
        return (Vec::new(), Vec::new());
    }
    let Some(runtime) = runtime() else {
        return (Vec::new(), Vec::new());
    };
    runtime.block_on(async {
        let displays = match moq_video::capture::displays().await {
            Ok(displays) => displays,
            Err(error) => {
                tracing::warn!("[share] could not list displays: {error:#}");
                Vec::new()
            }
        };
        let windows = match moq_video::capture::windows().await {
            Ok(windows) => windows,
            Err(error) => {
                tracing::warn!("[share] could not list windows: {error:#}");
                Vec::new()
            }
        };
        let displays = displays
            .into_iter()
            .map(|display| ShareOption {
                label: format!("{} \u{b7} {}\u{d7}{}", display.name, display.width, display.height),
                source: ShareSource::Display(Some(display.id)),
            })
            .collect();
        let windows = windows
            .into_iter()
            // Sharing the call's own window shows the call inside itself, a
            // tunnel of mirrors, to everyone in it.
            .filter(|window| !is_ours(&window.app))
            .map(|window| ShareOption {
                label: window_label(&window.app, &window.title),
                source: ShareSource::Window(window.id),
            })
            .collect();
        (displays, windows)
    })
}

/// Whether this build can share a screen here at all. Not on Wayland without
/// the `wayland-share` feature: capture would fall through to X11, which sees
/// only what XWayland draws, so a share would show the wrong thing rather than
/// fail.
pub fn available() -> bool {
    shares(
        cfg!(target_os = "linux"),
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
        cfg!(feature = "wayland-share"),
    )
}

fn shares(linux: bool, wayland: bool, portal: bool) -> bool {
    !(linux && wayland) || portal
}

/// Whether [`sources`] has anything to offer here, which decides whether the
/// bar shows a ▾ at all. Cheap: an environment test, no listing.
pub fn lists() -> bool {
    lists_sources(cfg!(target_os = "linux"), std::env::var_os("WAYLAND_DISPLAY").is_some())
}

/// Whether this platform gives us a list to offer. **Not on Wayland:** there
/// `displays()` lists XWayland's outputs, and an `x11:` id would capture only
/// what XWayland draws. The portal's own picker chooses instead. Same test as
/// moq-video's (`WAYLAND_DISPLAY` set).
fn lists_sources(linux: bool, wayland: bool) -> bool {
    !(linux && wayland)
}

/// Whether the bar offers Change screen beside Share. Cheap, like [`lists`].
pub fn offers_switch(sharing: bool) -> bool {
    switches_here(sharing, lists())
}

/// Only while our share runs, and only where there is no list: a list's ▾
/// already switches, and without one (Wayland) the only other way to another
/// screen was Stop and Share again.
fn switches_here(sharing: bool, lists: bool) -> bool {
    sharing && !lists
}

/// Whether a window belongs to this app: "Vdr" as a bundle, "vdr" from a
/// terminal.
fn is_ours(app: &str) -> bool {
    app.eq_ignore_ascii_case("vdr")
}

/// How a window reads in the menu: its app and its title, short enough for
/// one line.
fn window_label(app: &str, title: &str) -> String {
    const MAX: usize = 48;
    let full = match (app.is_empty(), title.is_empty()) {
        (_, true) => app.to_string(),
        (true, false) => title.to_string(),
        (false, false) => format!("{app} \u{2014} {title}"),
    };
    if full.chars().count() <= MAX {
        full
    } else {
        let cut: String = full.chars().take(MAX - 1).collect();
        format!("{cut}\u{2026}")
    }
}

/// The share's frame rate. Text needs sharpness more than motion, and macOS
/// sends fewer frames while the screen is still, so "low, rising with motion"
/// happens without logic of ours.
const SHARE_FPS: u32 = 15;

/// Bits per pixel per frame: twice the camera's 0.05, at half its frame rate,
/// so each frame gets four times the camera's bits. This is the share's
/// quality floor -- moq-video's encoder config has no quality or QP knob, so
/// bits per frame is the only floor there is.
const SHARE_BITS_PER_PIXEL: f64 = 0.1;

/// The share's bitrate bounds.
///
/// The minimum is also the floor its rate loop holds it to when the link is
/// short (`adapt`): below it text is unreadable, so a squeezed share gives up
/// bitrate to here, at its usual frame rate, and no further.
///
/// The ceiling bites above about 1.7 megapixels, so a 1080p or 1440p screen
/// gets fewer bits per pixel than the floor above asks for. That is the
/// default on purpose: the rate loop only ever lowers a share from its
/// ceiling, so the ceiling is what it sends on a link with room to spare, and
/// a default share should not be the biggest thing on someone's uplink.
/// [`SHARP_MAX_BPS`] lifts it, for one share at a time, when the sharer asks.
pub(super) const SHARE_MIN_BPS: u64 = 600_000;
const SHARE_MAX_BPS: u64 = 2_500_000;

/// The ceiling under [`ShareQuality::Sharp`]: high enough that the largest
/// size we encode ([`MAX_SHARE`], 1440p at 15 fps, 5.5 Mbps) gets the full
/// bits-per-pixel floor, with a little room.
///
/// **A deliberate act, per share.** The rate loop lowers it when the link
/// cannot carry it, but on a link that can it is more than twice Standard's
/// upload, so it is never the starting point and never carried over: the
/// sharer turns it on while sharing, and every share begins at Standard.
const SHARP_MAX_BPS: u64 = 6_000_000;

/// How much upload a share may spend, as the sharer chose it.
///
/// Only the ceiling differs. Frame rate, bits per pixel, the size cap and the
/// minimum are the same for both, so the two give identical rates for any
/// screen small enough to sit under the lower ceiling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShareQuality {
    /// Capped at [`SHARE_MAX_BPS`].
    #[default]
    Standard,
    /// Capped at [`SHARP_MAX_BPS`].
    Sharp,
}

impl ShareQuality {
    /// Its name in the log.
    pub fn key(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Sharp => "sharp",
        }
    }

    fn max_bps(self) -> u64 {
        match self {
            Self::Standard => SHARE_MAX_BPS,
            Self::Sharp => SHARP_MAX_BPS,
        }
    }
}

/// The chosen [`ShareQuality`], shared between the bar that sets it and the
/// share thread that reads it. An atomic rather than a watch: the share loop
/// already wakes for every frame and only needs to look.
#[derive(Clone, Default)]
pub(super) struct QualityChoice(Arc<std::sync::atomic::AtomicBool>);

impl QualityChoice {
    fn get(&self) -> ShareQuality {
        if self.0.load(std::sync::atomic::Ordering::Relaxed) {
            ShareQuality::Sharp
        } else {
            ShareQuality::Standard
        }
    }

    fn set(&self, quality: ShareQuality) {
        self.0
            .store(quality == ShareQuality::Sharp, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The largest size we encode. A 4K monitor would otherwise ask the software
/// encoder for 8-megapixel frames.
const MAX_SHARE: (u32, u32) = (2560, 1440);

/// How often a still screen is re-sent. macOS sends nothing while nothing
/// changes, so without this a joiner and the decoder's live edge would wait
/// for the next change. One near-empty frame a second is the price.
const HEARTBEAT: Duration = Duration::from_secs(1);

/// The keyframe interval, **by the wall clock.** Longer than the camera's two
/// seconds: a screen is mostly still, and a keyframe of a full screen is large.
///
/// The encoder's own interval is counted in frames, and a still screen sends
/// one frame a second ([`HEARTBEAT`]), so 4 s at 15 fps would be a keyframe a
/// minute -- a minute a late joiner waits for a picture. The loop cuts one
/// itself once this much time has passed; the encoder's count is the backstop
/// while frames flow at the full rate.
const KEYFRAME_EVERY: Duration = Duration::from_secs(4);

/// Each share's turn, so a share being replaced cannot write over the next
/// (see `PeerStats::begin_share`). Never `0`, which is nobody's.
static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Takes the next share's turn, and sets the quality back to Standard.
///
/// **The one place a share's quality is reset**, at the start of each share
/// rather than the end of the last: a share can end many ways (a stop, a
/// closed window, a failed set-up, a leave that does not wait for it), but
/// every share starts here, after the share it replaces has finished, so a
/// Sharp left over from it cannot reach the new one.
fn next_turn(quality: &QualityChoice) -> u64 {
    quality.set(ShareQuality::Standard);
    TURNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// The widest preview of our own share. The card it fills is a fraction of
/// the window, and every preview frame is copied back to the CPU at its own
/// size (about 1.6 MB of I420 at 1280×826), so it is kept under the encode size.
const PREVIEW_MAX_WIDTH: u32 = 1280;

/// The preview's size for an encode size: the same shape, at most
/// [`PREVIEW_MAX_WIDTH`] wide, even, never larger than the frame.
fn preview_size(width: u32, height: u32) -> (u32, u32) {
    if width <= PREVIEW_MAX_WIDTH {
        return (width & !1, height & !1);
    }
    let scaled = (height as u64 * PREVIEW_MAX_WIDTH as u64 / width as u64) as u32;
    (PREVIEW_MAX_WIDTH, (scaled & !1).max(2))
}

/// One preview frame from a captured one. `None` if the platform refuses;
/// the share goes on without a preview frame rather than failing.
///
/// **Scaled where the frame lives, then read back small.** moq-video's
/// `Output::Cpu` would download the whole capture first and scale it on the
/// CPU, so the native resize is used instead (a GPU transfer on macOS) and only
/// the scaled surface is read back, by `from_decoded`. A frame already at
/// preview size is read back as it is, without a resize.
fn preview(frame: &moq_video::Frame) -> Option<crate::camera::Frame> {
    let size = frame.size();
    let (width, height) = preview_size(size.width, size.height);
    if (width, height) == (size.width, size.height) {
        let i420 = frame
            .surface
            .to_i420()
            .map_err(|error| tracing::debug!("[share] no preview frame: {error:#}"))
            .ok()?;
        return Some(crate::camera::Frame {
            width,
            height,
            timestamp: Duration::from_micros(frame.timestamp.as_micros().unwrap_or(0) as u64),
            pixels: crate::camera::Pixels::I420(i420.into_owned().into_data().into()),
        });
    }
    let scaled = frame
        .resize(
            moq_video::Size::new(width.max(2), height.max(2)),
            &moq_video::resize::Config::default(),
        )
        .map_err(|error| tracing::debug!("[share] no preview frame: {error:#}"))
        .ok()?;
    from_decoded(scaled)
}

/// How long a stop may take before the leave goes on without it.
pub(super) const STOP_WITHIN: Duration = Duration::from_millis(500);

/// A source that ends twice within this is gone, not resizing.
const REOPEN_WINDOW: Duration = Duration::from_secs(2);

/// The share's frame rate as the encoder takes it.
fn share_rate() -> moq_video::FrameRate {
    moq_video::FrameRate::new(SHARE_FPS, 1).expect("a positive whole frame rate")
}

/// The size to encode a `width` x `height` source at: its own size, divided by
/// the smallest whole factor that brings it within [`MAX_SHARE`], rounded down
/// to even (4:2:0 halves each axis).
fn share_size(width: u32, height: u32) -> (u32, u32) {
    let (max_w, max_h) = MAX_SHARE;
    let factor = width.div_ceil(max_w).max(height.div_ceil(max_h)).max(1);
    let even = |value: u32| ((value / factor) & !1).max(2);
    (even(width), even(height))
}

/// The share's bitrate at a size: [`SHARE_BITS_PER_PIXEL`] at [`SHARE_FPS`],
/// within the bounds, the ceiling being `quality`'s.
fn share_bitrate(width: u32, height: u32, quality: ShareQuality) -> u64 {
    let bits = width as f64 * height as f64 * SHARE_FPS as f64 * SHARE_BITS_PER_PIXEL;
    (bits as u64).clamp(SHARE_MIN_BPS, quality.max_bps())
}

/// The encoder config for a share at `width` x `height` and `quality`, keeping
/// `kind` (the probe's choice) when given one.
fn encoder_config(
    width: u32,
    height: u32,
    quality: ShareQuality,
    kind: Option<moq_video::encode::Backend>,
) -> moq_video::encode::Config {
    let mut config = moq_video::encode::Config::new(width, height, share_rate());
    config.bitrate = Some(moq_net::bandwidth::Rate::from_bps(share_bitrate(width, height, quality)));
    config.join = KEYFRAME_EVERY;
    if let Some(kind) = kind {
        config.backend = kind;
    }
    config
}

/// Why a capture is opened, which decides whether the system may restore the
/// screen it granted last time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opening {
    /// A person asked: Share pressed, a pick from the list, or Change screen.
    Asked,
    /// The same source again after it ended by itself (a resize, a
    /// renegotiation), in the middle of a share.
    Reopened,
}

impl Opening {
    /// Whether the system's picker must be shown rather than the last grant
    /// restored. With the portal's restore token in hand the portal restores
    /// the last screen without a picker, which is right for a reopen and
    /// wrong for a press: a person could never choose another screen (see
    /// [`Grant`]).
    fn asks_afresh(self) -> bool {
        self == Self::Asked
    }
}

/// The capture config for a share of `source`, under `grant`.
fn capture_config(source: &ShareSource, grant: &mut Grant) -> moq_video::capture::Config {
    let mut config = moq_video::capture::Config::default();
    config.source = grant.source(source);
    config.framerate = Some(share_rate());
    config.cursor = moq_video::capture::Cursor::Drawn;
    config
}

/// A capture just opened, with the grant it was opened under.
type Opened = (moq_video::capture::Stream, Grant);

/// A pick of another screen, opened while the current one goes on.
type Pick = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Opened, moq_video::Error>>>>;

/// Puts the system's picker up for another screen. Owns its config, so the
/// share loop can hold it across frames.
fn pick(source: &ShareSource) -> Pick {
    // Empty, as for any opening a person asked for.
    let mut grant = Grant::default();
    let config = capture_config(source, &mut grant);
    Box::pin(async move { moq_video::capture::open(&config).await.map(|stream| (stream, grant)) })
}

/// What went wrong, in words for the bar.
fn problem(error: &moq_video::Error, macos: bool) -> String {
    match error {
        moq_video::Error::PermissionDenied(_) if macos => "Screen recording is off for Vdr: turn it on in System Settings \u{203a} Privacy & Security \u{203a} Screen & System Audio Recording, then reopen Vdr".to_string(),
        // The portal's refusal: the person closed or cancelled its dialog.
        moq_video::Error::PermissionDenied(_) => "Screen sharing was cancelled".to_string(),
        other => {
            let text = other.to_string();
            let short: String = text.chars().take(80).collect();
            format!("Could not share the screen: {short}")
        }
    }
}

/// Everything a share needs from its call attempt.
#[derive(Clone)]
pub(super) struct Call {
    /// Our outbound origin, where the screen's broadcast is created.
    pub outbound: moq_net::origin::Producer,
    /// Our endpoint id, which names the broadcast.
    pub me: String,
    /// Ourselves: `sharing` while we publish, and why a share failed.
    pub local: Arc<PeerStats>,
    /// Set when a session comes back; the screen's flag is ours to take.
    pub keyframe: Arc<Keyframes>,
    /// Where our own card's preview goes.
    pub preview: FrameSlot,
    /// The quality the sharer chose for the running share.
    pub quality: QualityChoice,
    /// Where the share's cap and the bytes it sends are recorded.
    pub metrics: Arc<Metrics>,
    /// The call's send budget, which the share reserves from and follows.
    pub link: adapt::Link,
    /// Presses of Change screen (see [`ShareWish::switch`]).
    pub switches: watch::Receiver<u64>,
}

/// One share in progress, from the serving task's side.
struct Running {
    source: ShareSource,
    /// Tells the share thread to stop. Dropping it says the same.
    stop: oneshot::Sender<()>,
    /// Resolves (sent or dropped) once the share has finished its media and
    /// closed its broadcast.
    done: oneshot::Receiver<()>,
}

impl Running {
    /// Stops the share and waits for it to finish, however long that takes.
    ///
    /// Unbounded on purpose when replacing: a share still setting up its
    /// encoder can take longer than [`STOP_WITHIN`], and a replacement started
    /// alongside it would have two shares announcing one path.
    async fn finish(self) {
        let Running { stop, done, .. } = self;
        let _ = stop.send(());
        let _ = done.await;
    }

    /// Stops the share and waits for it within [`STOP_WITHIN`], for a leave,
    /// which must not hang on it.
    async fn stop(self) {
        let key = self.source.key();
        if tokio::time::timeout(STOP_WITHIN, self.finish()).await.is_err() {
            tracing::warn!("[share] {key} did not stop within {STOP_WITHIN:?}");
        }
    }
}

/// Serves the person's wish to share for one call attempt: starts a share when
/// `wanted` holds a source, replaces it when the source changes, stops it on
/// `None`, and stops it on `quit` before returning.
///
/// **One share per person.** Picking another source replaces the current one;
/// several people sharing at once is several of these.
///
/// A share that ends by itself -- the source closed, the system's own "stop
/// sharing", a refused permission -- sets `wanted` back to `None`, so the
/// button shows it has ended.
pub(super) async fn serve(call: Call, wanted: ShareWish, mut quit: oneshot::Receiver<()>) {
    let mut wishes = wanted.wish.subscribe();
    let mut running: Option<Running> = None;
    loop {
        let wish = wishes.borrow_and_update().clone();
        if wish != running.as_ref().map(|running| running.source.clone()) {
            if let Some(previous) = running.take() {
                // Raced against a leave, which bounds it instead.
                let key = previous.source.key();
                tokio::select! {
                    () = previous.finish() => {}
                    _ = &mut quit => {
                        tracing::warn!("[share] leaving while {key} was still stopping");
                        return;
                    }
                }
            }
            if let Some(source) = wish {
                running = start(source, call.clone());
            }
        }
        let ended = async {
            match running.as_mut() {
                Some(running) => {
                    let _ = (&mut running.done).await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = &mut quit => break,
            changed = wishes.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            () = ended => {
                if let Some(ended) = running.take() {
                    wanted.clear_if(&ended.source);
                }
            }
        }
    }
    if let Some(running) = running.take() {
        running.stop().await;
    }
}

/// Starts a share on its own thread.
fn start(source: ShareSource, call: Call) -> Option<Running> {
    let (stop, stopped) = oneshot::channel();
    let (finished, done) = oneshot::channel();
    // Taken here, on the serving task, so turns begin in the order the person
    // asked for them, whatever order the threads run in.
    let turn = next_turn(&call.quality);
    call.local.begin_share(turn);
    let spawned = std::thread::Builder::new().name("share".into()).spawn({
        let source = source.clone();
        move || {
            let Some(runtime) = runtime() else {
                tracing::warn!("[share] no runtime, so the screen cannot be shared");
                return;
            };
            {
                // Dropped before `finished` is, on a panic too.
                let _ended = Ended {
                    local: call.local.clone(),
                    turn,
                };
                runtime.block_on(share(source, call, turn, stopped));
            }
            let _ = finished.send(());
        }
    });
    match spawned {
        Ok(_) => Some(Running { source, stop, done }),
        Err(error) => {
            tracing::warn!("[share] could not spawn the share thread: {error}");
            None
        }
    }
}

/// Says our share is over when its thread ends, whichever way it ends.
///
/// **A panic included.** `share` says so itself on every path it returns by,
/// but a panic skips that, and a `sharing` left on keeps the button green: a
/// press then only stops a share that is not there, and nothing but leaving
/// the call (which ends every turn) gave the button back.
struct Ended {
    local: Arc<PeerStats>,
    turn: u64,
}

impl Drop for Ended {
    fn drop(&mut self) {
        self.local.set_own_sharing(self.turn, false);
    }
}

/// Opens the capture, or reports why not. `None` when stopped first or refused.
/// `held` is the share's grant so far, empty before its first open.
async fn open(
    source: &ShareSource,
    opening: Opening,
    held: &Grant,
    stop: &mut oneshot::Receiver<()>,
    local: &PeerStats,
    turn: u64,
) -> Option<Opened> {
    let mut grant = held.for_opening(opening);
    let config = capture_config(source, &mut grant);
    // Raced against the stop: on macOS the open can sit behind the permission
    // alert, on Wayland behind the portal's picker.
    tokio::select! {
        _ = stop => None,
        opened = moq_video::capture::open(&config) => match opened {
            Ok(stream) => Some((stream, grant)),
            Err(error) => {
                tracing::warn!("[share] could not open {}: {error:#}", source.key());
                local.set_own_share_problem(turn, problem(&error, cfg!(target_os = "macos")));
                None
            }
        },
    }
}

/// Whether the share has been told to stop, without waiting. A dropped sender
/// says the same as a sent stop.
fn stopped(stop: &mut oneshot::Receiver<()>) -> bool {
    !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

/// One share, start to finish, on the share thread.
///
/// **A stop is honoured during set-up too**, not only once frames flow: the
/// probe and the encoder can take longer than a person takes to pick another
/// source, and a share that announced after being replaced would flash a tile
/// at everyone.
async fn share(source: ShareSource, call: Call, turn: u64, mut stop: oneshot::Receiver<()>) {
    let Call {
        outbound,
        me,
        local,
        keyframe,
        preview: shown,
        quality: chosen,
        metrics,
        link,
        mut switches,
    } = call;
    // A press of Change screen before this share began is not for it.
    switches.borrow_and_update();
    let fail = |text: String| local.set_own_share_problem(turn, text);
    let Some((mut stream, mut grant)) = open(&source, Opening::Asked, &Grant::default(), &mut stop, &local, turn).await else {
        return;
    };
    let (width, height) = share_size(stream.width(), stream.height());
    let quality = chosen.get();
    let mut config = encoder_config(width, height, quality, None);

    // The route owns the broadcast: created hidden so nobody finds it before
    // its catalog has something in it, and held for the whole share, since
    // dropping it withdraws the screen.
    let screen_route = match outbound.route(screen_path(&me), moq_net::origin::RouteOptions::hidden()) {
        Ok(route) => route,
        Err(error) => {
            tracing::warn!("[share] could not create the screen's broadcast: {error:#}");
            fail(format!("Could not share the screen: {error}"));
            return;
        }
    };
    let mut broadcast = screen_route.broadcast().clone();
    let (catalog, mut producer) = match video_track(&mut broadcast, &mut config, SCREEN_PRIORITY).await {
        Ok(parts) => parts,
        Err(error) => {
            tracing::warn!("[share] {error}");
            fail(format!("Could not share the screen: {error}"));
            broadcast.close();
            return;
        }
    };
    // The seam for the shared screen's own sound, which is not sent yet: it
    // would be published here, into this broadcast and its catalog, the way
    // `audio::publish` does the microphone beside the camera.
    let _audio: Option<moq_audio::encode::Publication> = None;
    let mut encoder = match moq_video::encode::Encoder::new(&config) {
        Ok(encoder) => encoder,
        Err(error) => {
            tracing::warn!("[share] could not build an encoder: {error:#}");
            fail(problem(&error, false));
            broadcast.close();
            return;
        }
    };
    if stopped(&mut stop) || !local.share_is_current(turn) {
        tracing::info!("[share] {} was stopped while it set up; not announcing it", source.key());
        broadcast.close();
        return;
    }
    if let Err(error) = screen_route.announce() {
        tracing::warn!("[share] could not announce the screen: {error:#}");
        fail(format!("Could not share the screen: {error}"));
        broadcast.close();
        return;
    }
    // A keyframe asked for before this share began is already answered: a
    // new encoder's first picture is one.
    keyframe.screen.store(false, std::sync::atomic::Ordering::Relaxed);
    // Written again as our routes change, as the camera's catalog is, so
    // someone who joins after a move still finds the screen (`fresh.rs`).
    let freshening = tokio::spawn(super::fresh::keep(catalog, keyframe.clone()));
    // Checked again: the announce is quick, but a stop can land during it,
    // and `sharing` must never be said by a share that is going. A stop seen
    // here also skips the loop, which must not poll a receiver `try_recv`
    // has already taken the value from.
    let going = stopped(&mut stop);
    if !going {
        local.set_own_sharing(turn, true);
        // Gated like `sharing`, and for the same reason: only the newest
        // share's numbers mean anything.
        if local.share_is_current(turn) {
            metrics.set_share_cap_kbps((share_bitrate(width, height, quality) / 1000) as u32);
        }
    }
    tracing::info!(
        "[share] sharing {} at {width}x{height}, {} kbps ({}), with {}",
        stream.label(),
        share_bitrate(width, height, quality) / 1000,
        quality.key(),
        encoder.name()
    );

    // The share's claim on the link, at its cap, for as long as it runs:
    // dropping it at the end hands the room back to the camera.
    let cap = share_bitrate(width, height, quality);
    let reservation = link.allocator.reserve(&producer.demand(), moq_net::bandwidth::Rate::from_bps(cap));
    let lane = Arc::new(adapt::Lane::default());
    lane.follow(reservation.consume());
    lane.set_ceiling(cap);
    if local.share_is_current(turn) {
        metrics.set_target_kbps(adapt::Stream::Share, (cap / 1000) as u32);
    }

    let outcome = if going {
        Ok(())
    } else {
        // Aborted when the share ends, which writes its summary.
        let rate = adapt::spawn(adapt::Follow {
            stream: adapt::Stream::Share,
            estimate: link.estimate.clone(),
            lane: lane.clone(),
            beside: Some(link.camera.clone()),
            metrics: metrics.clone(),
            shown: Box::new({
                let local = local.clone();
                move || local.share_is_current(turn)
            }),
        });
        let outcome = pump(&source, (&mut stream, &mut grant), &mut encoder, &mut producer, &mut config, Steering {
            keyframe: &keyframe,
            stop: &mut stop,
            local: &local,
            turn,
            preview: &shown,
            chosen: &chosen,
            quality,
            metrics: &metrics,
            lane: &lane,
            reservation: &reservation,
            switches: &mut switches,
        })
        .await;
        rate.abort();
        outcome
    };
    // Only the current share's: a replaced one finishing late must not blank
    // the next one's card.
    if local.share_is_current(turn) || !local.sharing() {
        shown.clear();
    }
    freshening.abort();
    match &outcome {
        Ok(()) => tracing::info!("[share] stopped sharing {}", source.key()),
        Err(error) => {
            tracing::warn!("[share] the share ended: {error}");
            let short: String = error.chars().take(80).collect();
            fail(format!("The screen share stopped: {short}"));
        }
    }
    drop(stream);

    // Media finished, then presence, then the broadcast, so the room hears
    // "stopped sharing" and loses the screen together.
    if let Ok(flushed) = encoder.flush_all() {
        if !flushed.is_empty() && producer.publish_all(&flushed).is_ok() {
            metrics.share_sent(payload_bytes(&flushed));
        }
    }
    producer.finish().ok();
    drop(reservation);
    if local.share_is_current(turn) {
        metrics.set_share_cap_kbps(0);
        metrics.set_target_kbps(adapt::Stream::Share, 0);
        metrics.set_slice_kbps(adapt::Stream::Share, None);
    }
    local.set_own_sharing(turn, false);
    broadcast.close();
}

/// What steers the share loop from outside it.
struct Steering<'a> {
    keyframe: &'a Keyframes,
    stop: &'a mut oneshot::Receiver<()>,
    local: &'a PeerStats,
    turn: u64,
    preview: &'a FrameSlot,
    /// The person's choice of quality, which can change mid-share.
    chosen: &'a QualityChoice,
    /// The quality the encoder was opened at.
    quality: ShareQuality,
    metrics: &'a Metrics,
    /// Where the rate loop leaves a new bitrate, and learns of a new ceiling.
    lane: &'a adapt::Lane,
    /// The share's claim on the link, moved with its ceiling.
    reservation: &'a moq_net::bandwidth::Reservation,
    /// Presses of Change screen.
    switches: &'a mut watch::Receiver<u64>,
}

/// Replaces the encoder with one for `width` x `height` at `quality`, on the
/// same track, after flushing what the old one still holds.
///
/// **A new encoder, not `set_bitrate`.** Some backends refuse a rate above the
/// one they opened at (see `adapt`), and Sharp is exactly that. A rebuild is
/// what a resize already does, and the catalog follows the new parameter sets
/// by itself. Its first picture is a keyframe.
///
/// On an error the old encoder is still in place, flushed and usable, and
/// `config` is unchanged.
fn rebuild(
    encoder: &mut moq_video::encode::Encoder,
    producer: &mut super::fresh::Video,
    config: &mut moq_video::encode::Config,
    (width, height): (u32, u32),
    quality: ShareQuality,
    metrics: &Metrics,
) -> Result<(), String> {
    if let Ok(flushed) = encoder.flush_all() {
        if !flushed.is_empty() && producer.publish_all(&flushed).is_ok() {
            metrics.share_sent(payload_bytes(&flushed));
        }
    }
    let next = encoder_config(width, height, quality, Some(config.backend.clone()));
    *encoder = moq_video::encode::Encoder::new(&next)
        .map_err(|error| format!("could not rebuild the encoder: {error:#}"))?;
    *config = next;
    Ok(())
}

/// The bitrate the share's current encoder opened at.
fn opened_at(config: &moq_video::encode::Config) -> u64 {
    config.bitrate.map_or(0, |rate| rate.as_bps())
}

/// Tells the budget about an encoder rebuilt at `cap`: the reservation moves
/// with it, the encoder goes back to where the link was holding it, if it
/// was, and the rate loop learns the new ceiling, which starts it a new
/// policy. Returns the rate the encoder is now at.
fn retarget(
    encoder: &mut moq_video::encode::Encoder,
    lane: &adapt::Lane,
    reservation: &moq_net::bandwidth::Reservation,
    before: u64,
    cap: u64,
    metrics: Option<&Metrics>,
) -> u64 {
    reservation.update(moq_net::bandwidth::Rate::from_bps(cap));
    let mut rate = cap;
    if let Some(bitrate) = adapt::reapply(lane.current(), before, cap) {
        match encoder.set_bitrate(moq_net::bandwidth::Rate::from_bps(bitrate)) {
            Ok(()) => rate = bitrate,
            Err(error) => tracing::warn!("[share] could not move the encoder to {bitrate} bps: {error:#}"),
        }
    }
    if let Some(metrics) = metrics {
        metrics.set_target_kbps(adapt::Stream::Share, (rate / 1000) as u32);
    }
    lane.set_ceiling(cap);
    rate
}

/// The share was told to stop while it waited.
struct Stopped;

/// Waits for a pick that was up when the shared screen ended. `Ok(None)` if
/// the person cancelled it or it failed. On `Err` the stop has been taken and
/// must not be polled again: return.
async fn settle(
    pending: Pick,
    stop: &mut oneshot::Receiver<()>,
) -> Result<Option<Opened>, Stopped> {
    tracing::info!("[share] the shared screen ended while another was being picked; waiting for the pick");
    tokio::select! {
        _ = stop => Err(Stopped),
        picked = pending => Ok(picked
            .map_err(|error| tracing::info!("[share] no other screen picked: {error:#}"))
            .ok()),
    }
}

/// Reads, encodes and publishes until stopped or the source is gone.
///
/// `Ok` for an ending that is nobody's fault: a stop, or the source going away
/// (a closed window, the system's own "stop sharing"). `Err` for a failure.
///
/// The capture and its grant are replaced together: after Change screen a
/// reopen must restore the screen picked last, not the one before it.
async fn pump(
    source: &ShareSource,
    (stream, grant): (&mut moq_video::capture::Stream, &mut Grant),
    encoder: &mut moq_video::encode::Encoder,
    producer: &mut super::fresh::Video,
    config: &mut moq_video::encode::Config,
    steering: Steering<'_>,
) -> Result<(), String> {
    let Steering {
        keyframe,
        stop,
        local,
        turn,
        preview: shown,
        chosen,
        quality: mut using,
        metrics,
        lane,
        reservation,
        switches,
    } = steering;
    let current = |local: &PeerStats| local.share_is_current(turn);
    // The rate the encoder is at, so a target it is already at is not sent
    // to it: on a link with no estimate the share is then never retuned at
    // all, as before it had a rate loop.
    let mut rate = opened_at(config);
    // **Our own clock**, not the capture's: a reopened capture restarts its
    // timeline, and the stream's timestamps must keep rising across that.
    let started = Instant::now();
    // The last frame sent, re-sent with a fresh time when the screen is still.
    let mut last: Option<moq_video::Frame> = None;
    let mut reopened: Option<Instant> = None;
    let mut sent = 0u32;
    let mut repeats = 0u32;
    let mut since = Instant::now();
    // The first picture of a new encoder is a keyframe.
    let mut keyed = Instant::now();
    // The picker Change screen put up, while it is up. **Awaited beside the
    // frames, not instead of them**: a person can take many seconds to
    // choose, and the room goes on seeing the screen already shared until
    // they do. If they cancel, that screen simply goes on.
    let mut picking: Option<Pick> = None;
    // Whether Change screen can still reach us; the bar's side never goes
    // while the app runs, but a closed channel must not wake the loop forever.
    let mut switchable = true;
    // A new capture to take over from the current one: the same source
    // reopened, or another screen picked.
    let mut incoming: Option<Opened> = None;
    loop {
        if let Some((fresh, held)) = incoming.take() {
            // The old capture goes here, closing its portal session.
            *stream = fresh;
            *grant = held;
            last = None;
            let (width, height) = share_size(stream.width(), stream.height());
            if (width, height) != (config.width, config.height) {
                let before = opened_at(config);
                rebuild(encoder, producer, config, (width, height), using, metrics)?;
                keyed = Instant::now();
                // The rate follows the size, so a resize can move the cap.
                let cap = share_bitrate(width, height, using);
                rate = retarget(encoder, lane, reservation, before, cap, current(local).then_some(metrics));
                if current(local) {
                    metrics.set_share_cap_kbps((cap / 1000) as u32);
                }
                tracing::info!("[share] source now {width}x{height}");
            }
        }
        // Never waits past a keyframe that is due, so a still screen re-sends
        // its last frame as that keyframe, on time.
        let wait = HEARTBEAT
            .min(KEYFRAME_EVERY.saturating_sub(keyed.elapsed()))
            .max(Duration::from_millis(10));
        let read = tokio::select! {
            _ = &mut *stop => return Ok(()),
            changed = switches.changed(), if switchable && picking.is_none() => {
                match changed {
                    Ok(()) => {
                        tracing::info!("[share] asking for another screen");
                        picking = Some(pick(source));
                    }
                    Err(_) => switchable = false,
                }
                continue;
            }
            picked = async { picking.as_mut().expect("polled only while picking").await }, if picking.is_some() => {
                picking = None;
                match picked {
                    Ok(fresh) => {
                        tracing::info!("[share] switching to {}", fresh.0.label());
                        incoming = Some(fresh);
                    }
                    // The portal's refusal: the person closed or cancelled
                    // its picker.
                    Err(moq_video::Error::PermissionDenied(_)) => {
                        tracing::info!("[share] no other screen picked; still sharing {}", stream.label());
                    }
                    Err(error) => {
                        tracing::warn!("[share] could not open another screen, still sharing {}: {error:#}", stream.label());
                    }
                }
                continue;
            }
            read = tokio::time::timeout(wait, stream.read()) => read,
        };
        // Whether this frame is new: only new ones reach our card's preview.
        let fresh;
        let mut frame = match read {
            Ok(Ok(Some(frame))) => {
                fresh = true;
                frame
            }
            Err(_still) => match last.take() {
                Some(frame) => {
                    fresh = false;
                    repeats += 1;
                    frame
                }
                None => continue,
            },
            // A benign end (a resize, a renegotiation): reopen once, the same
            // source, on the same broadcast.
            Ok(Ok(None)) => {
                // A pick that is up is what the person wants next, so it is
                // waited for rather than raced by a reopen for the portal.
                if let Some(pending) = picking.take() {
                    match settle(pending, stop).await {
                        Err(Stopped) => return Ok(()),
                        Ok(Some(fresh)) => {
                            incoming = Some(fresh);
                            continue;
                        }
                        Ok(None) => {}
                    }
                }
                if reopened.is_some_and(|at| at.elapsed() < REOPEN_WINDOW) {
                    return Ok(());
                }
                reopened = Some(Instant::now());
                tracing::info!("[share] {} ended; reopening it", source.key());
                let Some(fresh) = open(source, Opening::Reopened, grant, stop, local, turn).await else {
                    return Ok(());
                };
                incoming = Some(fresh);
                continue;
            }
            Ok(Err(error)) => {
                tracing::info!("[share] the source is gone: {error:#}");
                if let Some(pending) = picking.take() {
                    if let Ok(Some(fresh)) = settle(pending, stop).await {
                        incoming = Some(fresh);
                        continue;
                    }
                }
                return Ok(());
            }
        };
        // A quality chosen mid-share applies from this frame. A failed rebuild
        // keeps the old encoder and is not retried until the choice changes
        // again.
        let wanted = chosen.get();
        if wanted != using {
            let size = (config.width, config.height);
            let before = opened_at(config);
            match rebuild(encoder, producer, config, size, wanted, metrics) {
                Ok(()) => {
                    keyed = Instant::now();
                    let cap = share_bitrate(size.0, size.1, wanted);
                    rate = retarget(encoder, lane, reservation, before, cap, current(local).then_some(metrics));
                    if current(local) {
                        metrics.set_share_cap_kbps((cap / 1000) as u32);
                    }
                    tracing::info!(
                        "[share] now {} kbps ({}) at {}x{}",
                        share_bitrate(size.0, size.1, wanted) / 1000,
                        wanted.key(),
                        size.0,
                        size.1
                    );
                }
                Err(error) => tracing::warn!("[share] staying at {}: {error}", using.key()),
            }
            using = wanted;
        }
        // The link's word, applied on the frame about to be encoded, since this
        // thread owns the encoder. Never above what the encoder opened at: a
        // target worked out for the ceiling before a rebuild can land after
        // it, and raising is the rebuild's job.
        if let Some(bitrate) = lane.take().map(|bitrate| bitrate.min(opened_at(config))) {
            if bitrate != rate {
                match encoder.set_bitrate(moq_net::bandwidth::Rate::from_bps(bitrate)) {
                    Ok(()) => rate = bitrate,
                    Err(error) => tracing::warn!("[share] could not move the encoder to {bitrate} bps: {error:#}"),
                }
            }
        }
        // Asked for on the frame about to be encoded, which this thread owns.
        let rejoined = keyframe.screen.swap(false, std::sync::atomic::Ordering::Relaxed);
        if rejoined || keyed.elapsed() >= KEYFRAME_EVERY {
            match encoder.cut() {
                Ok(()) => tracing::debug!(
                    "[share] keyframe after {:.1} s{}",
                    keyed.elapsed().as_secs_f32(),
                    if rejoined { ", for a rejoined session" } else { "" }
                ),
                Err(error) => tracing::warn!("[share] could not ask the encoder for a keyframe: {error:#}"),
            }
            // Reset either way: a backend that cannot cut would otherwise be
            // asked on every frame.
            keyed = Instant::now();
        }
        if frame.size() != encoder.size() {
            frame = frame
                .resize(encoder.size(), &moq_video::resize::Config::default())
                .map_err(|error| format!("could not scale the screen: {error:#}"))?;
        }
        frame.timestamp = moq_net::Timestamp::from_micros(started.elapsed().as_micros() as u64)
            .map_err(|error| format!("timestamp out of range: {error:#}"))?;
        let encoded = encoder
            .encode_all(&frame)
            .map_err(|error| format!("encode failed: {error:#}"))?;
        if !encoded.is_empty() {
            producer
                .publish_all(&encoded)
                .map_err(|error| format!("publish failed: {error:#}"))?;
            metrics.share_sent(payload_bytes(&encoded));
        }
        // **After** the encode and publish, so the preview never delays what
        // the room sees. Fresh frames only: a still screen's re-send changes
        // nothing on the card. And only while this share is the current one
        // and not told to stop: a share abandoned by a leave could otherwise
        // paint into the card of the share that replaced it, and never clear.
        if fresh && local.share_is_current(turn) {
            if let Some(seen) = preview(&frame) {
                shown.publish(seen);
            }
        }
        last = Some(frame);
        sent += 1;
        if since.elapsed() >= Duration::from_secs(10) {
            tracing::debug!(
                "[share] {:.1} fps sent ({repeats} of {sent} repeats of a still screen)",
                sent as f32 / since.elapsed().as_secs_f32()
            );
            sent = 0;
            repeats = 0;
            since = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retina_laptop_is_shared_at_its_own_size() {
        assert_eq!(share_size(1710, 1106), (1710, 1106));
    }

    #[test]
    fn a_4k_display_is_halved() {
        assert_eq!(share_size(3840, 2160), (1920, 1080));
        // 5K halves exactly to the cap; a 6K one needs a third.
        assert_eq!(share_size(5120, 2880), (2560, 1440));
        assert_eq!(share_size(6016, 3384), (2004, 1128));
    }

    #[test]
    fn sizes_are_always_even_and_never_zero() {
        for (w, h) in [(1711, 1107), (3, 3), (1, 1), (0, 0), (2561, 1441), (7680, 4320)] {
            let (sw, sh) = share_size(w, h);
            assert!(sw % 2 == 0 && sh % 2 == 0, "{w}x{h} gave {sw}x{sh}");
            assert!(sw >= 2 && sh >= 2, "{w}x{h} gave {sw}x{sh}");
            assert!(sw <= MAX_SHARE.0 && sh <= MAX_SHARE.1, "{w}x{h} gave {sw}x{sh}");
        }
    }

    #[test]
    fn the_bitrate_is_clamped_at_both_ends() {
        let standard = ShareQuality::Standard;
        assert_eq!(share_bitrate(1710, 1106, standard), SHARE_MAX_BPS);
        assert_eq!(share_bitrate(1280, 800, standard), 1_536_000);
        assert_eq!(share_bitrate(320, 200, standard), SHARE_MIN_BPS);
        assert_eq!(share_bitrate(7680, 4320, standard), SHARE_MAX_BPS);
        assert_eq!(SHARE_MAX_BPS, 2_500_000, "Standard's ceiling is what it always was");
    }

    #[test]
    fn standard_caps_1080p_and_1440p_at_its_ceiling() {
        assert_eq!(share_bitrate(1920, 1080, ShareQuality::Standard), 2_500_000);
        assert_eq!(share_bitrate(2560, 1440, ShareQuality::Standard), 2_500_000);
    }

    #[test]
    fn sharp_gives_large_screens_the_full_bits_per_pixel() {
        // 0.1 bits per pixel at 15 fps, unclamped.
        assert_eq!(share_bitrate(1920, 1080, ShareQuality::Sharp), 3_110_400);
        assert_eq!(share_bitrate(2560, 1440, ShareQuality::Sharp), 5_529_600);
        // The largest size we encode fits under the ceiling...
        let (w, h) = MAX_SHARE;
        assert!(share_bitrate(w, h, ShareQuality::Sharp) < SHARP_MAX_BPS);
        // ...which still holds for a size we never encode.
        assert_eq!(share_bitrate(7680, 4320, ShareQuality::Sharp), SHARP_MAX_BPS);
    }

    #[test]
    fn sharp_changes_nothing_under_the_standard_ceiling() {
        for (w, h) in [(320, 200), (1280, 800), (1440, 900), (1600, 1000)] {
            assert_eq!(
                share_bitrate(w, h, ShareQuality::Sharp),
                share_bitrate(w, h, ShareQuality::Standard),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn the_encoder_is_configured_at_the_chosen_quality() {
        let rate = |quality| encoder_config(2560, 1440, quality, None).bitrate.map(|rate| rate.as_bps());
        assert_eq!(rate(ShareQuality::Standard), Some(2_500_000));
        assert_eq!(rate(ShareQuality::Sharp), Some(5_529_600));
    }

    #[test]
    fn the_quality_is_standard_until_chosen() {
        let wish = ShareWish::new();
        assert_eq!(wish.quality(), ShareQuality::Standard);
        wish.set_quality(ShareQuality::Sharp);
        assert_eq!(wish.quality_choice().get(), ShareQuality::Sharp, "a share reads what the bar set");
        wish.set_quality(ShareQuality::Standard);
        assert_eq!(wish.quality(), ShareQuality::Standard);
    }

    #[test]
    fn every_share_starts_at_standard() {
        let wish = ShareWish::new();
        wish.set_quality(ShareQuality::Sharp);
        let first = next_turn(&wish.quality_choice());
        assert_eq!(wish.quality(), ShareQuality::Standard, "a Sharp left from the last share is gone");
        let second = next_turn(&wish.quality_choice());
        assert!(second > first, "turns still advance");
        assert_eq!(wish.quality(), ShareQuality::Standard);
    }

    #[test]
    fn wayland_offers_no_list() {
        assert!(!lists_sources(true, true));
        assert!(lists_sources(true, false), "X11 lists");
        assert!(lists_sources(false, false));
        // WAYLAND_DISPLAY means nothing off Linux.
        assert!(lists_sources(false, true));
    }

    #[test]
    fn wayland_shares_only_through_the_portal() {
        assert!(!shares(true, true, false));
        assert!(shares(true, true, true));
        assert!(shares(true, false, false), "X11 shares without it");
        assert!(shares(false, true, false), "WAYLAND_DISPLAY means nothing off Linux");
    }

    #[test]
    fn our_own_windows_are_not_offered() {
        assert!(is_ours("Vdr"));
        assert!(is_ours("vdr"));
        assert!(!is_ours("Safari"));
    }

    #[test]
    fn window_labels_fit_one_line() {
        assert_eq!(window_label("Safari", "Docs"), "Safari \u{2014} Docs");
        assert_eq!(window_label("Finder", ""), "Finder");
        let long = window_label("Code", &"x".repeat(100));
        assert_eq!(long.chars().count(), 48);
        assert!(long.ends_with('\u{2026}'));
    }

    #[test]
    fn every_change_of_wish_is_numbered() {
        let wish = ShareWish::new();
        let start = wish.generation();
        wish.set(Some(ShareSource::Display(None)));
        assert_eq!(wish.generation(), start + 1);
        // A share ending clears only its own wish.
        wish.clear_if(&ShareSource::Window("other".into()));
        assert_eq!(wish.generation(), start + 1);
        assert!(wish.get().is_some());
        wish.clear_if(&ShareSource::Display(None));
        assert_eq!((wish.generation(), wish.get()), (start + 2, None));
    }

    #[test]
    fn only_wayland_s_unnamed_display_goes_through_the_portal() {
        let main = ShareSource::Display(None);
        assert!(through_portal(&main, true, true));
        assert!(!through_portal(&main, false, true), "X11 captures the main display itself");
        assert!(!through_portal(&main, true, false), "no portal built in");
        assert!(
            !through_portal(&ShareSource::Display(Some("x11:0".into())), true, true),
            "an XWayland display named by id is X11's"
        );
        assert!(!through_portal(&ShareSource::Window("1".into()), true, true));
    }

    /// The portal's grant itself, on a build that has one: a reopen shares
    /// the share's selection (and so its restore token), anything asked for
    /// gets a new one.
    #[cfg(all(target_os = "linux", feature = "wayland-share"))]
    #[test]
    fn a_reopen_keeps_the_share_s_grant_and_a_press_does_not() {
        let main = ShareSource::Display(None);
        let mut held = Grant::default();
        let first = held.source_on(&main, true);
        let selection = held.selection.clone().expect("made on the first open");
        assert_eq!(first, moq_video::capture::Source::Portal(selection.clone()));
        assert_eq!(held.source_on(&main, true), first, "made once, then kept");

        let mut reopened = held.for_opening(Opening::Reopened);
        assert_eq!(reopened.source_on(&main, true), first, "a reopen restores the same grant");

        let mut asked = held.for_opening(Opening::Asked);
        assert!(asked.selection.is_none(), "a press starts empty");
        assert_ne!(asked.source_on(&main, true), first, "a new selection, so the picker comes up");

        let mut x11 = Grant::default();
        assert_eq!(x11.source_on(&main, false), main.capture(), "X11 is not the portal's");
        assert!(x11.selection.is_none());
    }

    #[test]
    fn a_press_asks_afresh_and_a_reopen_may_restore() {
        assert!(Opening::Asked.asks_afresh(), "a person's press puts the picker up");
        assert!(!Opening::Reopened.asks_afresh(), "the same screen reopened mid-share keeps its grant");
    }

    #[test]
    fn change_screen_shows_only_while_sharing_without_a_list() {
        assert!(switches_here(true, false), "sharing on Wayland");
        assert!(!switches_here(false, false), "nothing to change before a share");
        assert!(!switches_here(true, true), "a list's arrow switches instead");
        assert!(!switches_here(false, true));
    }

    #[test]
    fn a_share_hears_only_switches_made_while_it_runs() {
        let wish = ShareWish::new();
        let mut switches = wish.switches();
        wish.switch();
        // What a share does as it starts.
        switches.borrow_and_update();
        assert!(!switches.has_changed().unwrap(), "a press before the share is not for it");
        wish.switch();
        assert!(switches.has_changed().unwrap());
    }

    #[test]
    fn a_share_thread_that_ends_says_so_even_by_panicking() {
        let local = Arc::new(PeerStats::default());
        local.begin_share(7);
        local.set_own_sharing(7, true);
        let ended = std::thread::spawn({
            let local = local.clone();
            move || {
                let _ended = Ended { local, turn: 7 };
                panic!("a share thread failing");
            }
        })
        .join();
        assert!(ended.is_err());
        assert!(!local.sharing(), "the button is not left on");

        // A replaced share's thread cannot turn the next one off.
        local.begin_share(8);
        local.set_own_sharing(8, true);
        drop(Ended { local: local.clone(), turn: 7 });
        assert!(local.sharing());
    }

    #[test]
    fn previews_are_at_most_1280_wide_and_even() {
        assert_eq!(preview_size(976, 490), (976, 490));
        assert_eq!(preview_size(977, 491), (976, 490));
        assert_eq!(preview_size(2560, 1440), (1280, 720));
        assert_eq!(preview_size(1728, 1116), (1280, 826));
    }

    #[test]
    fn keys_tell_sources_apart() {
        let keys = [
            ShareSource::Display(None).key(),
            ShareSource::Display(Some("1".into())).key(),
            ShareSource::Window("1".into()).key(),
        ];
        assert_eq!(keys.iter().collect::<std::collections::HashSet<_>>().len(), 3);
    }

    #[test]
    fn problems_are_sentences() {
        let denied = moq_video::Error::PermissionDenied("x".into());
        assert!(problem(&denied, true).starts_with("Screen recording is off for Vdr"));
        assert_eq!(problem(&denied, false), "Screen sharing was cancelled");
        let gone = moq_video::Error::SourceUnavailable("no window".into());
        assert!(problem(&gone, true).starts_with("Could not share the screen: "));
    }
}
