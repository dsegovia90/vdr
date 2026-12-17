//! The room as a picture, the Topology tab's content: relays as squares
//! (a backup relay's framed twice), people as circles (a host-coloured ring
//! on those who can host), and a
//! line for every link: white while media travels on it, either way, grey
//! while it is held with nothing on it, dashed while it is only assumed.
//! Which way media travels is shown by motion: short white dashes drift
//! along a carrying line from sender to receiver, two lanes side by side on
//! a link that carries both ways (see `web_layout::dashes`).
//!
//! **Painted by a widget, not an inline SVG.** Blitz re-serialises an inline
//! SVG's subtree and hands it to usvg again on any change, then replays it as
//! vectors on every paint, and nothing inside it takes a click. A widget
//! returns a recorded `Scene`, which is cached here and rebuilt only when the
//! picture or the size it is painted at changes. Names and click targets are
//! ordinary elements over it, placed in percentages of the same square.
//!
//! **The dashes are the only thing redrawn per frame.** The lines and the
//! nodes are two cached scenes; a frame is their commands copied with the
//! dashes between them (one path per dash width), which is all
//! `Scene::append_scene` would do too: a recorded scene is a list of
//! commands, so there is nothing cheaper to append. The drift is worked out
//! from the wall-clock time of the paint, never from a count of frames, so
//! the speed is the same at any frame rate and a late frame lands where the
//! dashes should be by then.
//!
//! **Redrawn at the display's rate, and only while something moves.** This
//! is the one widget whose `requires_redraw` is ever `true`, and only while
//! the switch is on, a line moves and blitz is still painting it. Blitz-shell
//! (read in its source) asks every widget after resolving the document, and
//! if any says yes, asks winit for another redraw once this one is painted;
//! the surface presents with `AutoVsync`, so that is one frame per refresh of
//! the display, with no thread or timer of ours and no work for the virtual
//! DOM. A timer at 16 ms would instead beat against the refresh (inferred,
//! not seen) and wake the virtual DOM every frame for nothing. Each of these
//! redraws repaints the whole window, which is accepted here because the map
//! is on screen only while someone is looking at it.
//!
//! **Nothing at all while it cannot be seen.** It is mounted only while the
//! window is open on its tab: dropping it removes the widget, and with it the
//! only `true`. Its poller stops when it is dropped, builds the model once a
//! second, and sends only when it differs, because any wake of the page
//! repaints the whole window. Blitz skips painting a widget that measures
//! 0×0, so a widget not painted for [`STALE`] stops asking, and asks again
//! the first time it is painted after that. And it is what asks the room for
//! its routes: mounting sets `map_open` on our entry and dropping clears it,
//! which is all the call reads (`call.rs`).
//!
//! **What people say is drawn, not what we infer** (see `net::web`). A direct
//! call meets nowhere, so it has no relay and no assumed lines; its one line
//! is the session between the two, drawn once the other's media is heard.
//!
//! **How healthy the meeting place and each host look from here** (see
//! `net::health`) is a small badge at a node's top right: its colour the
//! tiles' signal bars', its shape a second cue for anyone who cannot tell
//! the colours apart (a disc good, a half disc held, a triangle sluggish, a
//! hollow ring unknown). The call writes the verdicts only while the map is
//! open, rounded to what is shown, and the drawing holds the verdict alone,
//! so a round trip that moves rewrites the words under the map but does not
//! rebuild the picture. Nobody else gets a badge, and the node itself, its
//! ring and its lines are drawn as without one.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyrender::{PaintScene, RenderContext, Scene};
use blitz_dom::node::ComputedStyles;
use dioxus_native::prelude::*;
use dioxus_native::winit::window::Window;
use dioxus_native::{CustomWidgetAttr, Widget};
use peniko::kurbo::{Affine, BezPath, Circle, CircleSegment, Point, Rect, Stroke, Vec2};
use peniko::{Color, Fill};

use super::super::colour;
use super::network::roster_of;
use crate::channel::use_channel;
use crate::net::arrival::Arrival;
use crate::net::health::{self, Health, Why};
use crate::net::web::{self, Kind, State, Web};
use crate::net::{Participant, PeerStats};
use crate::settings::Settings;
use crate::web_layout::{self, Place, Side, Way};

/// How often the poller builds the model. What it reads moves once a second
/// at most (reports, presence), so faster would only find the same room.
const POLL: Duration = Duration::from_secs(1);

/// A widget blitz has not painted for this long is not on screen (it
/// measures 0×0), so it stops asking for redraws. Many frames at any refresh
/// rate, so a slow frame never stops the drift by mistake.
const STALE: Duration = Duration::from_millis(250);

/// What the widget paints, worked out on the interface's side so the paint
/// only turns it into shapes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Drawing {
    dots: Vec<Dot>,
    lines: Vec<Line>,
    /// Which dot is selected, by index.
    selected: Option<usize>,
}

impl Drawing {
    /// Whether any line has dashes to drift, which is when the map asks for
    /// redraws.
    fn moves(&self) -> bool {
        self.lines.iter().any(|line| line.moving)
    }

    /// Whether a backup relay is drawn, which is when the legend names one.
    fn has_backup(&self) -> bool {
        self.dots.iter().any(|dot| dot.kind == Kind::Backup)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Dot {
    kind: Kind,
    can_host: bool,
    me: bool,
    place: Place,
    /// Off the selected node's paths: drawn faint.
    dim: bool,
    /// A relay with no link at all: nobody reaches it.
    lonely: bool,
    /// Its badge: the verdict only, never the figures behind it.
    health: Option<Health>,
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    a: usize,
    b: usize,
    state: State,
    /// How far it bows off straight, from [`web_layout::bows`].
    bow: f64,
    /// Streams from `a` to `b`, and from `b` to `a`.
    forth: u32,
    back: u32,
    /// Off the selected node's paths: drawn faint.
    dim: bool,
    /// Has dashes drifting along it ([`web_layout::moving`]).
    moving: bool,
}

/// The drawing and a count that moves whenever it changes, shared between
/// the component, which writes it while rendering, and the widget, which
/// reads it while painting. Both run on the interface's thread, never at
/// once, so a `RefCell`; the paint still only tries to borrow it.
#[derive(Default)]
struct Canvas {
    generation: u64,
    drawing: Drawing,
}

/// Plain colours: nothing here goes through CSS. The grey of a link with
/// nothing on it is well below the white of one carrying, so the two are
/// told apart by brightness and not only by thickness.
const PERSON: Color = Color::from_rgb8(82, 82, 82);
const PERSON_EDGE: Color = Color::from_rgb8(163, 163, 163);
const ME: Color = Color::from_rgb8(229, 229, 229);
const RELAY: Color = Color::from_rgb8(64, 64, 64);
const RELAY_EDGE: Color = Color::from_rgb8(212, 212, 212);
const QUIET: Color = Color::from_rgb8(120, 120, 120);
const FLOWING: Color = Color::from_rgb8(245, 245, 245);
/// A carrying line under moving dashes: a light grey, so the pure white
/// dashes stand out from it. White dashes over grey rather than dark gaps
/// over white, because on the near-black square the eye follows the
/// brightest thing, and that should be what moves; the line stays well
/// above a held line's grey, so carrying still reads as carrying.
const UNDER: Color = Color::from_rgb8(150, 150, 150);
const DASH: Color = Color::from_rgb8(255, 255, 255);
const SELECTED: Color = Color::from_rgb8(255, 255, 255);
/// The square's background (`bg-neutral-950`, `oklch(14.5% 0 0)` in sRGB):
/// a badge sits on a disc of it, so it is cut out of the host ring and the
/// lines under it rather than touching them.
const BACKGROUND: Color = Color::from_rgb8(10, 10, 10);
/// How much of its strength anything off the selected node's paths keeps.
const DIMMED: f32 = 0.25;

/// How a line is drawn: one path for each, rather than one per line, which
/// keeps a full room's scene small.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Look {
    /// A link with a session and nothing on it.
    Held { strong: bool },
    /// Someone who says nothing, guessed onto the meeting place.
    Assumed { strong: bool },
    /// A link media travels on, by [`web_layout::stream_width`] of every
    /// stream on it, light grey under dashes and white without.
    Carrying { width: u8, under: bool },
}

/// The cached picture: the lines and the nodes apart, so a frame can put
/// the dashes between them, and the two together for a paint with none.
struct Layers {
    lines: Scene,
    nodes: Scene,
    both: Scene,
}

/// Paints a [`Drawing`] into whatever square fits the box it is given.
struct MapPaint {
    canvas: Rc<RefCell<Canvas>>,
    /// The last layers, and what they were painted for: generation, width,
    /// height, scale. Blitz asks every widget to paint on every window
    /// paint, so this is what keeps an unchanged map from being redrawn.
    cached: Option<((u64, u32, u32, u64), Layers)>,
    /// When the drift began: a dash's place is the time since, at
    /// [`web_layout::DASH_SPEED`].
    began: Instant,
    /// When blitz last painted it, which it does only while it measures more
    /// than 0×0.
    painted: Option<Instant>,
    /// To ask for the first redraw after a pause (see [`MapPaint::paint`]).
    window: Option<Arc<dyn Window>>,
}

impl Widget for MapPaint {
    /// `true` makes blitz redraw the whole window at the display's refresh
    /// rate, so only while it is wanted: see [`MapPaint::animating_at`].
    fn requires_redraw(&self) -> bool {
        self.animating_at(Instant::now())
    }

    /// Blitz asks [`Widget::requires_redraw`] before painting, so the paint
    /// that ends a pause (the switch turned on, a line starting to carry, the
    /// map painted again after measuring 0×0) is seen too late to be followed
    /// by another. That paint asks for the next redraw itself, and from then
    /// on the answer is yes.
    fn paint(&mut self, _render_ctx: &mut dyn RenderContext, _styles: &ComputedStyles, width: u32, height: u32, scale: f64) -> Scene {
        let (scene, resume) = self.paint_at(width, height, scale, Instant::now());
        if resume {
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
        scene
    }
}

impl MapPaint {
    fn new(canvas: Rc<RefCell<Canvas>>, window: Option<Arc<dyn Window>>) -> MapPaint {
        MapPaint { canvas, cached: None, began: Instant::now(), painted: None, window }
    }

    /// Whether any line has dashes drifting, with the switch on: the drawing
    /// says so ([`Drawing::moves`]).
    fn moves(&self) -> bool {
        self.canvas.try_borrow().is_ok_and(|canvas| canvas.drawing.moves())
    }

    /// Whether to ask for redraws at `now`: something moves, and blitz has
    /// painted the widget within [`STALE`], so it is on screen.
    fn animating_at(&self, now: Instant) -> bool {
        self.moves() && self.painted.is_some_and(|at| now.saturating_duration_since(at) < STALE)
    }

    /// A paint at `now`, and whether it must ask for the next redraw itself
    /// because it ends a pause.
    fn paint_at(&mut self, width: u32, height: u32, scale: f64, now: Instant) -> (Scene, bool) {
        let resume = self.moves() && !self.animating_at(now);
        let scene = self.scene_at(width, height, scale, now);
        self.painted = Some(now);
        (scene, resume)
    }

    /// The scene at `now`: the dashes wherever the time since [`Self::began`]
    /// puts them.
    fn scene_at(&mut self, width: u32, height: u32, scale: f64, now: Instant) -> Scene {
        let Ok(canvas) = self.canvas.try_borrow() else {
            return self.cached.as_ref().map(|(_, layers)| layers.both.clone()).unwrap_or_default();
        };
        let key = (canvas.generation, width, height, scale.to_bits());
        if self.cached.as_ref().is_none_or(|(cached, _)| *cached != key) {
            let (lines, nodes) = draw(&canvas.drawing, width, height, scale);
            let mut both = lines.clone();
            both.commands.extend(nodes.commands.iter().cloned());
            self.cached = Some((key, Layers { lines, nodes, both }));
        }
        let Some((_, layers)) = &self.cached else { return Scene::new() };
        if !canvas.drawing.moves() {
            return layers.both.clone();
        }
        let travelled = now.saturating_duration_since(self.began).as_secs_f64() * web_layout::DASH_SPEED;
        let dashes = dash_layer(&canvas.drawing, width, height, scale, travelled);
        let mut scene = layers.lines.clone();
        scene.commands.extend(dashes.commands);
        scene.commands.extend(layers.nodes.commands.iter().cloned());
        scene
    }
}

/// Where the unit square sits in a `width` × `height` box: its side, and its
/// top left corner.
fn square(width: u32, height: u32) -> (f64, Point) {
    let side = f64::from(width.min(height));
    (side, Point::new((f64::from(width) - side) / 2.0, (f64::from(height) - side) / 2.0))
}

/// A line's ends and the control point of its bow, in the box's pixels: off
/// the middle along the normal `web_layout::bows` measures from, the middle
/// itself when straight.
fn curve(drawing: &Drawing, line: &Line, side: f64, corner: Point) -> Option<(Point, Point, Point)> {
    let (a, b) = (drawing.dots.get(line.a)?, drawing.dots.get(line.b)?);
    let at = |place: &Place| Point::new(corner.x + place.x * side, corner.y + place.y * side);
    let (from, to) = (at(&a.place), at(&b.place));
    let along = to - from;
    let normal = Vec2::new(-along.y, along.x) / along.hypot().max(f64::MIN_POSITIVE);
    Some((from, from.midpoint(to) + normal * (line.bow * side), to))
}

/// The dashes of every moving line at `travelled` logical pixels of drift:
/// one path per width, pure white.
fn dash_layer(drawing: &Drawing, width: u32, height: u32, scale: f64, travelled: f64) -> Scene {
    let mut scene = Scene::new();
    let (side, corner) = square(width, height);
    let mut paths: Vec<(u8, BezPath)> = Vec::new();
    for line in drawing.lines.iter().filter(|line| line.moving) {
        let Some((from, control, to)) = curve(drawing, line, side, corner) else { continue };
        let clear = |dot: usize| {
            drawing.dots.get(dot).map_or(0.0, |dot| dot.place.reach(dot.kind) * side) + web_layout::DASH_CLEAR * scale
        };
        let base = web_layout::stream_width(line.forth + line.back);
        for (way, offset) in web_layout::lanes(line.forth, line.back) {
            let (start, end, clear_start, clear_end) = match way {
                Way::Forth => (from, to, clear(line.a), clear(line.b)),
                Way::Back => (to, from, clear(line.b), clear(line.a)),
            };
            // A lone lane covers its line; two side by side are each thin
            // enough to leave a sliver of the line between them.
            let thick = if offset == 0.0 { base + 0.5 } else { web_layout::LANE_APART };
            let key = (thick * 2.0) as u8;
            let at = match paths.iter().position(|(seen, _)| *seen == key) {
                Some(at) => at,
                None => {
                    paths.push((key, BezPath::new()));
                    paths.len() - 1
                }
            };
            let path = &mut paths[at].1;
            let bend = web_layout::Bend { from: (start.x, start.y), control: (control.x, control.y), to: (end.x, end.y) };
            let dashes = web_layout::dashes(bend, (clear_start, clear_end), offset * scale, travelled, scale);
            for ((x0, y0), (x1, y1)) in dashes {
                path.move_to((x0, y0));
                path.line_to((x1, y1));
            }
        }
    }
    for (key, path) in &paths {
        scene.stroke(&Stroke::new(f64::from(*key) / 2.0 * scale), Affine::IDENTITY, DASH, None, path);
    }
    scene
}

/// The shapes of `drawing` in a `width` × `height` box of device pixels, the
/// unit square centred in it at its shorter side: the lines, and the nodes
/// to go over them.
fn draw(drawing: &Drawing, width: u32, height: u32, scale: f64) -> (Scene, Scene) {
    let mut scene = Scene::new();
    let (side, corner) = square(width, height);
    let at = |place: &Place| Point::new(corner.x + place.x * side, corner.y + place.y * side);

    // Lines first, under the nodes: a path per look and strength.
    let quiet = drawing.lines.iter().filter(|line| line.state != State::Flowing).count();
    let mut paths: Vec<((Look, bool), BezPath)> = Vec::new();
    for line in &drawing.lines {
        let Some((from, control, to)) = curve(drawing, line, side, corner) else { continue };
        let touches = drawing.selected.is_some_and(|selected| selected == line.a || selected == line.b);
        let look = match line.state {
            State::Held => Look::Held { strong: touches },
            State::Assumed => Look::Assumed { strong: touches },
            State::Flowing => Look::Carrying {
                width: (web_layout::stream_width(line.forth + line.back) * 2.0) as u8,
                under: line.moving,
            },
        };
        let at = match paths.iter().position(|(seen, _)| *seen == (look, line.dim)) {
            Some(at) => at,
            None => {
                paths.push(((look, line.dim), BezPath::new()));
                paths.len() - 1
            }
        };
        let path = &mut paths[at].1;
        path.move_to(from);
        path.quad_to(control, to);
    }
    // Grey under white, and the faint under the strong.
    paths.sort_by_key(|((look, dim), _)| (!*dim, *look));
    for ((look, dim), path) in &paths {
        let faded = |alpha: f32| if *dim { alpha * DIMMED } else { alpha };
        let (stroke, colour) = match *look {
            Look::Carrying { width, under } => (
                Stroke::new(f64::from(width) / 2.0 * scale),
                if under { UNDER.with_alpha(faded(1.0)) } else { FLOWING.with_alpha(faded(0.95)) },
            ),
            Look::Held { strong } => {
                (Stroke::new(scale), QUIET.with_alpha(faded(web_layout::quiet_alpha(quiet, State::Held, strong))))
            }
            Look::Assumed { strong } => (
                Stroke::new(scale).with_dashes(0.0, [4.0 * scale, 3.0 * scale]),
                QUIET.with_alpha(faded(web_layout::quiet_alpha(quiet, State::Assumed, strong))),
            ),
        };
        scene.stroke(&stroke, Affine::IDENTITY, colour, None, path);
    }
    let lines = std::mem::take(&mut scene);

    let host = colour::rgb(colour::HOST).map_or(SELECTED, |[r, g, b]| Color::from_rgb8(r, g, b));
    for (index, dot) in drawing.dots.iter().enumerate() {
        let centre = at(&dot.place);
        let size = dot.place.size * side;
        let faded = |colour: Color, alpha: f32| colour.with_alpha(if dot.dim { alpha * DIMMED } else { alpha });
        match dot.kind {
            Kind::Relay | Kind::Backup => {
                let square = Rect::from_center_size(centre, (size, size));
                let edge = square.inset(-0.5 * scale);
                if dot.lonely {
                    // Nobody reaches it: hollow-looking and dashed, not merely
                    // idle.
                    scene.fill(Fill::NonZero, Affine::IDENTITY, faded(RELAY, 0.45), None, &square);
                    let dashed = Stroke::new(scale).with_dashes(0.0, [3.0 * scale, 2.0 * scale]);
                    scene.stroke(&dashed, Affine::IDENTITY, faded(RELAY_EDGE, 0.5), None, &edge);
                } else {
                    scene.fill(Fill::NonZero, Affine::IDENTITY, faded(RELAY, 1.0), None, &square);
                    scene.stroke(&Stroke::new(scale), Affine::IDENTITY, faded(RELAY_EDGE, 1.0), None, &edge);
                }
                // A backup: the same square with a second frame inside, so
                // it reads as a relay, another one. Not a colour: the host
                // colour means "can host" and the badges' colours are health.
                // Not dashed: a dashed edge is a relay nobody reaches.
                if dot.kind == Kind::Backup && size > 7.0 * scale {
                    let inner = square.inset(-2.5 * scale);
                    scene.stroke(&Stroke::new(scale), Affine::IDENTITY, faded(RELAY_EDGE, 1.0), None, &inner);
                }
            }
            Kind::Participant => {
                let circle = Circle::new(centre, size / 2.0);
                scene.fill(Fill::NonZero, Affine::IDENTITY, faded(if dot.me { ME } else { PERSON }, 1.0), None, &circle);
                if dot.can_host {
                    // Inside the circle's edge, so a host is no larger.
                    let ring = Circle::new(centre, (size / 2.0 - scale).max(scale));
                    scene.stroke(&Stroke::new(2.0 * scale), Affine::IDENTITY, faded(host, 1.0), None, &ring);
                } else {
                    scene.stroke(&Stroke::new(scale), Affine::IDENTITY, faded(PERSON_EDGE, 0.6), None, &circle);
                }
            }
        }
        if drawing.selected == Some(index) {
            let around = Circle::new(centre, dot.place.reach(dot.kind) * side + 3.0 * scale);
            scene.stroke(&Stroke::new(1.5 * scale), Affine::IDENTITY, SELECTED, None, &around);
        }
        if let Some(health) = dot.health {
            badge(&mut scene, health, centre, dot.place.reach(dot.kind) * side, size, scale, &faded);
        }
    }
    (lines, scene)
}

/// A node's health colour, as the tiles' signal bars have it.
fn health_colour(health: Health) -> &'static str {
    match health {
        Health::Good => colour::GOOD,
        Health::Held => colour::HELD,
        Health::Sluggish => colour::POOR,
        Health::Unknown => colour::UNKNOWN,
    }
}

/// How a badge is drawn, beside its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Disc,
    HalfDisc,
    Triangle,
    Ring,
}

fn shape(health: Health) -> Shape {
    match health {
        Health::Good => Shape::Disc,
        Health::Held => Shape::HalfDisc,
        Health::Sluggish => Shape::Triangle,
        Health::Unknown => Shape::Ring,
    }
}

/// A node's health badge, at 45° to its top right just outside its `reach`
/// (in pixels), sized by the node's `size`, on a disc of the background a
/// pixel and a half wider. The disc is opaque even on a dimmed node: it is a
/// gap, not a shape, and a faint one would let the line under it through.
fn badge(scene: &mut Scene, health: Health, centre: Point, reach: f64, size: f64, scale: f64, faded: &dyn Fn(Color, f32) -> Color) {
    let r = (3.0 * scale).max(0.22 * size);
    let at = centre + Vec2::new(1.0, -1.0) * ((reach + 0.5 * r) / std::f64::consts::SQRT_2);
    let ink = colour::rgb(health_colour(health)).map_or(SELECTED, |[r, g, b]| Color::from_rgb8(r, g, b));
    let ink = faded(ink, 1.0);
    scene.fill(Fill::NonZero, Affine::IDENTITY, BACKGROUND, None, &Circle::new(at, r + 1.5 * scale));
    match shape(health) {
        Shape::Disc => scene.fill(Fill::NonZero, Affine::IDENTITY, ink, None, &Circle::new(at, r)),
        Shape::HalfDisc => {
            // The lower half, from three o'clock clockwise round to nine.
            let half = CircleSegment::new(at, r, 0.0, 0.0, std::f64::consts::PI);
            scene.fill(Fill::NonZero, Affine::IDENTITY, ink, None, &half);
            scene.stroke(&Stroke::new(scale), Affine::IDENTITY, ink, None, &Circle::new(at, r - 0.5 * scale));
        }
        Shape::Triangle => {
            // Point up, its corners on the disc's circle.
            let corner = |turn: f64| {
                let angle = (turn - 90.0f64).to_radians();
                at + Vec2::new(angle.cos(), angle.sin()) * r
            };
            let mut path = BezPath::new();
            path.move_to(corner(0.0));
            path.line_to(corner(120.0));
            path.line_to(corner(240.0));
            path.close_path();
            scene.fill(Fill::NonZero, Affine::IDENTITY, ink, None, &path);
        }
        Shape::Ring => scene.stroke(&Stroke::new(scale), Affine::IDENTITY, ink, None, &Circle::new(at, r - 0.5 * scale)),
    }
}

/// The room as we see it: us from `local`, everyone else from their entry,
/// and where the room meets. Outside a room there is no meeting place to
/// draw, only people, and a line to whoever's media reaches us straight.
fn gather(me: &str, local: &PeerStats, roster: &[(String, Arc<PeerStats>)]) -> Web {
    let mut people = vec![web::person(me, true, local)];
    people.extend(roster.iter().map(|(id, stats)| web::person(id, false, stats)));
    // In a room we send somewhere, or meet at an endpoint, or hold a
    // session; a direct call does none of these. Inferred from what the
    // call thread sets, not from a flag of its own: none exists.
    let in_room = local.sending().is_some() || local.meets_at().is_some() || !local.held().is_empty();
    if !in_room {
        // Outside a room the call thread marks a peer's arrival direct only
        // once their broadcast is heard over the one session between us,
        // which carries ours too: media flows both ways on it. A peer not
        // yet heard has no line, as in a room.
        let straight: Vec<&str> = roster
            .iter()
            .filter(|(_, stats)| stats.arrival() == Some(Arrival::Direct))
            .map(|(id, _)| id.as_str())
            .collect();
        return web::direct(web::build(&people, &[], None), me, &straight);
    }
    // What each receiver says, ours from the document we would send.
    let mut reported: BTreeMap<String, web::Reported> = BTreeMap::new();
    if let Some(ours) = local.routes_out().and_then(|document| web::read_routes(&document, me)) {
        reported.insert(me.to_string(), ours);
    }
    for (id, stats) in roster {
        if let Some(theirs) = stats.reported() {
            reported.insert(id.clone(), (*theirs).clone());
        }
    }
    let at = web::meeting(local.meets_at().as_ref(), me, &people);
    let relays: Vec<web::Relay> = at.relay.into_iter().collect();
    let web = web::build_reported(&people, &relays, Some(&at.venue), &reported);
    web::with_health(web, &at.venue, &local.health())
}

/// The model for this tick: the made-up room of `--fake-web`, or the real one.
fn model(fake: Option<(usize, usize, usize)>, tick: u64, me: &str, local: &PeerStats, roster: &[(String, Arc<PeerStats>)]) -> Web {
    match fake {
        Some((participants, relays, backups)) => web_layout::fake_with(participants, relays, backups, tick),
        None => gather(me, local, roster),
    }
}

/// What a node is called on the map.
fn label(node: &web::Node) -> String {
    match node.kind {
        _ if node.me => "You".to_string(),
        Kind::Participant => crate::name::label(node.name.as_deref(), &node.id),
        Kind::Relay => match &node.name {
            Some(name) => name.clone(),
            None if node.id == web::RELAY_ID => "Relay".to_string(),
            None if web::is_unnamed(&node.id) => "Unnamed relay".to_string(),
            None => format!("Relay {}", crate::name::short(&node.id)),
        },
        // By its tag alone: the node never holds a link.
        Kind::Backup => crate::net::backup::spoken(&node.id),
    }
}

/// The lines under the map about the selected node: what it is, then each
/// line with whether it is flagged.
struct Details {
    first: String,
    lines: Vec<(String, bool)>,
}

/// How a set of flows travels, in words: "via Relay", "directly", "via Host
/// A then Relay", each with how many when they differ.
fn ways(now: &Web, flows: &[&web::Flow]) -> String {
    let mut ways: BTreeMap<String, usize> = BTreeMap::new();
    for flow in flows {
        let between: Vec<String> = flow.between().iter().map(|&at| label(&now.nodes[at])).collect();
        let way = if between.is_empty() { "directly".to_string() } else { format!("via {}", between.join(" then ")) };
        *ways.entry(way).or_default() += 1;
    }
    let mut ways: Vec<(String, usize)> = ways.into_iter().collect();
    ways.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    match ways.as_slice() {
        [(way, _)] => way.clone(),
        _ => ways.iter().map(|(way, count)| format!("{way} ({count})")).collect::<Vec<_>>().join(", "),
    }
}

fn details(now: &Web, at: usize) -> Details {
    let node = &now.nodes[at];
    let mut first = match node.kind {
        Kind::Relay => format!("Relay: {} \u{b7} {}", label(node), crate::name::short(&node.id)),
        Kind::Participant => format!("Participant: {} \u{b7} {}", label(node), crate::name::short(&node.id)),
        // Its label is its tag already, and a short id of a tag is no id.
        Kind::Backup => format!("Backup relay: {}", label(node)),
    };
    if node.kind == Kind::Participant {
        first.push_str(if node.can_host { " \u{b7} can host" } else { " \u{b7} does not host" });
    }
    let mut lines = Vec::new();
    let out: Vec<&web::Flow> = now.flows.iter().filter(|flow| flow.sender() == at).collect();
    let into: Vec<&web::Flow> = now.flows.iter().filter(|flow| flow.receiver() == at).collect();
    let through = now.flows.iter().filter(|flow| flow.between().contains(&at)).count();
    if !out.is_empty() {
        lines.push((format!("sends to {}: {}", out.len(), ways(now, &out)), false));
    }
    if !into.is_empty() {
        lines.push((format!("receives from {}: {}", into.len(), ways(now, &into)), false));
    }
    if through > 0 {
        lines.push((format!("carries {through} of the room's streams"), false));
    }
    for disagreement in web::disagreements(now, &node.id) {
        let says = &now.nodes[disagreement.says];
        let says = if says.kind == Kind::Relay { "the relay".to_string() } else { label(says) };
        let count = disagreement.count;
        let seen = disagreement.seen;
        // A first hop that is the receiver itself is no hop at all.
        let arrive = match out.iter().filter(|flow| flow.path[1] == seen).all(|flow| flow.path.len() == 2) {
            true => "arrive directly".to_string(),
            false => format!("arrive first through {}", label(&now.nodes[seen])),
        };
        lines.push((format!("says it sends via {says}; {count} see it {arrive}"), true));
    }
    if lines.is_empty() {
        // Nobody has reported a path that touches it: say what presence
        // says, as before reports.
        fn other<'e>(edge: &'e web::Edge, id: &str) -> &'e str {
            if edge.from == id { &edge.to } else { &edge.from }
        }
        let theirs: Vec<&web::Edge> = now.edges.iter().filter(|edge| edge.from == node.id || edge.to == node.id).collect();
        let flowing: Vec<String> = theirs
            .iter()
            .filter(|edge| edge.state == State::Flowing)
            .filter_map(|edge| now.index_of(other(edge, &node.id)))
            .map(|at| label(&now.nodes[at]))
            .collect();
        let links = match theirs.len() {
            1 => "1 link".to_string(),
            n => format!("{n} links"),
        };
        let mut second = match flowing.len() {
            0 => format!("{links}, no media on any"),
            _ => format!("{links}; media travels with {}", flowing.join(", ")),
        };
        if theirs.iter().any(|edge| edge.state == State::Assumed) {
            second.push_str(" (one assumed: they say nothing about where they send)");
        }
        lines.push((second, false));
    }
    match node.kind {
        Kind::Backup => lines.push((backup_line(now, at), false)),
        Kind::Relay => {
            if let Some(line) = nobody_reaches(now, at) {
                lines.push((line, true));
            }
        }
        Kind::Participant => {}
    }
    if let Some(shown) = &node.health {
        let mut said = health_lines(shown);
        said.append(&mut lines);
        lines = said;
    }
    Details { first, lines }
}

/// Who uses a backup relay: how many hold a session to it (a line of any
/// kind to someone), and how many say their media goes there.
fn backup_line(now: &Web, at: usize) -> String {
    let id = &now.nodes[at].id;
    let holding = now
        .edges
        .iter()
        .filter_map(|edge| match (&edge.from, &edge.to) {
            (from, to) if from == id => Some(to),
            (from, to) if to == id => Some(from),
            _ => None,
        })
        .filter_map(|other| now.index_of(other))
        .filter(|&other| now.nodes[other].kind == Kind::Participant)
        .count();
    let sending = now.nodes.iter().filter(|node| node.says == Some(at)).count();
    let hold = match holding {
        1 => "1 holds a session to it".to_string(),
        n => format!("{n} hold a session to it"),
    };
    let send = match sending {
        1 => "1 sends through it".to_string(),
        n => format!("{n} send through it"),
    };
    format!("{hold}, {send}")
}

/// For a relay nobody reaches while a backup carries the room's media: that
/// it is out of the picture and which backup took over.
fn nobody_reaches(now: &Web, at: usize) -> Option<String> {
    let id = &now.nodes[at].id;
    if now.edges.iter().any(|edge| &edge.from == id || &edge.to == id) {
        return None;
    }
    let carrying: Vec<String> = (0..now.nodes.len())
        .filter(|&backup| now.nodes[backup].kind == Kind::Backup)
        .filter(|&backup| now.flows.iter().any(|flow| flow.between().contains(&backup)))
        .map(|backup| label(&now.nodes[backup]))
        .collect();
    (!carrying.is_empty()).then(|| format!("Nobody reaches it now; media goes through {}.", carrying.join(", ")))
}

/// What the map says about a node's health, each line with whether it is
/// flagged: the verdict, why, the figures, and whether better is on its way.
fn health_lines(shown: &health::Shown) -> Vec<(String, bool)> {
    let flagged = matches!(shown.shown, Health::Held | Health::Sluggish);
    let mut lines = vec![
        (format!("As seen from here: {}.", shown.shown.word()), flagged),
        (reason(shown.raw, shown.why, shown.views, shown.bad), false),
        (figures(shown), false),
    ];
    if shown.better_pending() {
        lines.push((
            format!("Looks better now; shown as {} until that has lasted {} seconds.", shown.shown.word(), health::HOLD.as_secs()),
            false,
        ));
    }
    lines
}

/// What a verdict rests on, in words.
fn reason(raw: Health, why: Why, views: usize, bad: usize) -> String {
    match (raw, why) {
        (Health::Good, Why::OwnRtt) => "Our own connection to it answers quickly.".to_string(),
        (Health::Held, Why::OwnRtt) => "Our own connection to it is slow to answer.".to_string(),
        (_, Why::OwnRtt) => "Our connection to it is very slow while another of ours is fast, so the trouble is likely there.".to_string(),
        (_, Why::OwnLoss) => "Some of what we send to it is lost. That can be our own connection too.".to_string(),
        (Health::Sluggish, Why::Reports) => {
            format!("{bad} of {views} streams people receive through it are poor, and not because of any one person.")
        }
        (Health::Held, Why::Reports) => {
            format!("{bad} of {views} streams people receive through it are held back, and not because of any one person.")
        }
        (_, Why::Reports) => format!("The {views} streams people receive through it look fine."),
        (_, Why::HereOnly) => {
            "Our own connection to it is very slow, but everyone receiving through it sees no trouble: likely slow from here only.".to_string()
        }
        (_, Why::Ours) => "Every connection of ours is slow, so this is likely our own connection, not it.".to_string(),
        (_, Why::None) => "Nothing to judge it by yet: no connection of ours to it, and too few reports through it.".to_string(),
    }
}

/// Our own session to it, in words, or that we hold none.
fn figures(shown: &health::Shown) -> String {
    let Some(session) = shown.session else {
        return "No connection of ours to it: judged only by what others receive through it.".to_string();
    };
    let rtt = match session.rtt_ms {
        Some(ms) => format!("Round trip about {ms} ms"),
        None => "Round trip not measured yet".to_string(),
    };
    let loss = match session.loss_pct {
        Some(0) => "under 1%".to_string(),
        Some(pct) => format!("{pct}%"),
        None => "not measured, we send it too little".to_string(),
    };
    let carrying = match (session.carrier, session.idle) {
        (true, _) => "carrying our media",
        (false, true) => "idle, keep-alives only",
        (false, false) => "not carrying our media",
    };
    format!("{rtt} \u{b7} loss on the way up {loss} \u{b7} {carrying}")
}

/// The map's drawing for one render: dots and the shown lines, dimmed for a
/// selection, and which lines have dashes drifting (`animate` is the
/// switch).
fn drawing_of(now: &Web, places: &[Place], shown: &web_layout::Shown, chosen: Option<usize>, animate: bool) -> Drawing {
    let focus = chosen.map(|at| web_layout::focus(now, at));
    let kinds: Vec<Kind> = now.nodes.iter().map(|node| node.kind).collect();
    let ends: Vec<(usize, usize, usize)> = shown
        .edges
        .iter()
        .filter_map(|&at| {
            let edge = &now.edges[at];
            Some((at, now.index_of(&edge.from)?, now.index_of(&edge.to)?))
        })
        .collect();
    let pairs: Vec<(usize, usize)> = ends.iter().map(|&(_, a, b)| (a, b)).collect();
    let bent = web_layout::bows(&kinds, places, &pairs);
    let moving: BTreeMap<usize, bool> =
        shown.edges.iter().copied().zip(web_layout::moving(now, shown, chosen, animate)).collect();
    let lines: Vec<Line> = ends
        .iter()
        .zip(&bent)
        .map(|(&(at, a, b), &bow)| {
            let edge = &now.edges[at];
            Line {
                a,
                b,
                state: edge.state,
                bow,
                forth: edge.forth,
                back: edge.back,
                dim: focus.as_ref().is_some_and(|focus| !focus.edges[at]),
                moving: moving.get(&at).copied().unwrap_or(false),
            }
        })
        .collect();
    let linked: Vec<bool> = {
        let mut linked = vec![false; now.nodes.len()];
        for edge in &now.edges {
            for end in [&edge.from, &edge.to] {
                if let Some(at) = now.index_of(end) {
                    linked[at] = true;
                }
            }
        }
        linked
    };
    let dots = now
        .nodes
        .iter()
        .zip(places)
        .enumerate()
        .map(|(at, (node, place))| Dot {
            kind: node.kind,
            can_host: node.can_host,
            me: node.me,
            place: *place,
            dim: focus.as_ref().is_some_and(|focus| !focus.nodes[at]),
            lonely: node.kind == Kind::Relay && !linked[at],
            health: node.health.as_ref().map(|shown| shown.shown),
        })
        .collect();
    Drawing { dots, lines, selected: chosen }
}

#[component]
pub(super) fn RoomMap(local: Arc<PeerStats>, participants: Signal<Vec<Participant>>, me: String) -> Element {
    let fake = crate::args::Args::get().fake_web;
    let roster = roster_of(&participants.read());
    let shared = use_hook(|| Arc::new(std::sync::Mutex::new((String::new(), Vec::<(String, Arc<PeerStats>)>::new()))));
    if let Ok(mut slot) = shared.lock() {
        *slot = (me.clone(), roster.clone());
    }
    // While mounted, the call follows everyone's routes for us; the drop
    // below lets them go.
    use_hook({
        let local = local.clone();
        move || local.set_map_open(true)
    });
    let mut room = use_signal({
        let local = local.clone();
        let me = me.clone();
        move || model(fake, 0, &me, &local, &roster)
    });

    let stop = use_hook(|| Arc::new(AtomicBool::new(false)));
    use_drop({
        let stop = stop.clone();
        let local = local.clone();
        move || {
            stop.store(true, Ordering::Relaxed);
            local.set_map_open(false);
        }
    });
    let tx = use_channel(move |next: Web| room.set(next));
    use_hook({
        let local = local.clone();
        let shared = shared.clone();
        let stop = stop.clone();
        let first = room.peek().clone();
        move || {
            let spawned = std::thread::Builder::new()
                .name("network-map".into())
                .spawn(move || {
                    let mut sent = first;
                    let mut tick = 0u64;
                    loop {
                        std::thread::sleep(POLL);
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        tick += 1;
                        let (me, roster) = shared.lock().map(|slot| slot.clone()).unwrap_or_default();
                        let next = model(fake, tick, &me, &local, &roster);
                        // Only a change is sent: any message wakes the page.
                        if next != sent {
                            if tx.unbounded_send(next.clone()).is_err() {
                                return;
                            }
                            sent = next;
                        }
                    }
                });
            if let Err(error) = spawned {
                tracing::warn!("could not spawn the room map's poller: {error}");
            }
        }
    });

    let mut selected = use_signal(|| None::<String>);
    let now = room();
    // Someone selected who has since left is nobody selected. Not written
    // back from here: a render does not write the signals it reads.
    let chosen = selected().filter(|id| now.index_of(id).is_some());
    let places = web_layout::layout(&now, chosen.as_deref());
    let shown = web_layout::shown_edges(&now, chosen.as_deref());
    let chosen_at = chosen.as_deref().and_then(|id| now.index_of(id));
    let mut animate = use_signal(|| Settings::load().animates_map());
    let drawing = drawing_of(&now, &places, &shown, chosen_at, animate());
    let lonely = drawing.dots.iter().any(|dot| dot.lonely);
    let backed = drawing.has_backup();
    let judged = drawing.dots.iter().any(|dot| dot.health.is_some());

    let window = use_hook(try_consume_context::<Arc<dyn Window>>);
    let canvas = use_hook(|| Rc::new(RefCell::new(Canvas::default())));
    let widget = use_hook({
        let canvas = canvas.clone();
        let window = window.clone();
        move || CustomWidgetAttr::new(MapPaint::new(canvas, window))
    });
    if let Ok(mut slot) = canvas.try_borrow_mut() {
        if slot.drawing != drawing {
            slot.drawing = drawing;
            slot.generation += 1;
        }
    }
    // This render is the change; ask for the paint that shows it, as the
    // video does, rather than trust that a render with no DOM change has one.
    if let Some(window) = &window {
        window.request_redraw();
    }

    // Names: outside each node, away from the middle where the lines are:
    // above the top, below the bottom, beside the sides. Each class a whole
    // literal, so Tailwind finds it.
    let labels: Vec<(String, &'static str, String, String)> = now
        .nodes
        .iter()
        .zip(&places)
        .filter(|(_, place)| place.named)
        .map(|(node, place)| {
            let name = web_layout::name_box(place, node.kind);
            let (class, vertical) = match name.side {
                Side::Above => ("absolute truncate text-center text-[10px] leading-tight text-neutral-300", format!("bottom:{:.2}%", (1.0 - name.edge) * 100.0)),
                Side::Below => ("absolute truncate text-center text-[10px] leading-tight text-neutral-300", format!("top:{:.2}%", name.edge * 100.0)),
                Side::Left => ("absolute truncate text-right text-[10px] leading-tight text-neutral-300", format!("top:{:.2}%", name.edge * 100.0)),
                Side::Right => ("absolute truncate text-left text-[10px] leading-tight text-neutral-300", format!("top:{:.2}%", name.edge * 100.0)),
            };
            let style = format!("left:{:.2}%;width:{:.2}%;{vertical}", name.left * 100.0, name.width * 100.0);
            (node.id.clone(), class, style, label(node))
        })
        .collect();
    // Click targets: larger than the dot, as the layout sized them.
    let targets: Vec<(String, String)> = now
        .nodes
        .iter()
        .zip(&places)
        .map(|(node, place)| {
            let across = place.hit;
            let style = format!(
                "left:{:.2}%;top:{:.2}%;width:{:.2}%;height:{:.2}%",
                (place.x - across / 2.0) * 100.0,
                (place.y - across / 2.0) * 100.0,
                across * 100.0,
                across * 100.0,
            );
            (node.id.clone(), style)
        })
        .collect();

    let about = chosen_at.map(|at| details(&now, at));
    let focus = match (&chosen_at, now.nodes.iter().position(|node| node.me)) {
        (Some(at), _) => label(&now.nodes[*at]),
        (None, Some(_)) => "your".to_string(),
        (None, None) => "nobody's".to_string(),
    };
    let hidden = match shown.hidden {
        0 => None,
        n if chosen_at.is_some() => Some(format!("{n} idle lines hidden: showing {focus}'s and every one carrying media.")),
        n => Some(format!("{n} idle lines hidden: showing {focus} own and every one carrying media. Click someone to see theirs.")),
    };
    let faked = fake.map(|(participants, relays, backups)| match backups {
        0 => format!("A made-up room (--fake-web): {participants} people, {relays} relays."),
        _ => format!("A made-up room (--fake-web): {participants} people, {relays} relays, {backups} backup relays."),
    });

    rsx! {
        // Square by the pane's width, up to 560 px, and no taller than the
        // pane leaves under the tab's heading: the widget paints whatever box
        // it gets, but the names over it assume the same square.
        //
        // **The height bound is `80vh - 136px`**: the window is 80vh tall
        // (`mod.rs`), less the pane's padding (48), the heading and a
        // two-line intro with their margins (88). At its tallest the window
        // is 680 px, which leaves 544 under a two-line intro and 564 under a
        // one-line one, which it is at that width: the 560 fits. Worked out
        // from the classes, not measured. The legend and the details under
        // the square may scroll; the square itself should not need to.
        // Never under 160 px, so a very short window still has a map rather
        // than a widget measuring 0x0, which blitz skips without a word;
        // `w-full` still keeps it within the pane's width, so it can never
        // make the pane scroll sideways.
        //
        // **Two boxes, deliberately.** As a flex item, taffy turns `w-full`
        // into a height through the aspect ratio *before* clamping the width
        // to its maximum, so in a pane wider than the maximum one box would
        // be that wide and as tall as the pane (read in taffy's source, not
        // seen). The outer box takes the clamped width; the square is a
        // block child of it, where taffy applies the ratio to the clamped
        // width too, whichever of the bounds above clamped it.
        div { class: "mt-4 w-full max-w-[max(160px,min(560px,80vh_-_136px))] shrink-0",
            div { class: "relative aspect-square w-full overflow-hidden rounded-md bg-neutral-950",
                // Sized by `inset-0` and, in case the renderer treats it as a
                // replaced element sized by its content, by `h-full w-full` too.
                object { class: "absolute inset-0 h-full w-full", "data": widget.clone() }
                for (id, class, style, text) in labels {
                    div {
                        key: "name-{id}",
                        class: "{class}",
                        style: "{style}",
                        "{text}"
                    }
                }
                // After the names, so they are on top and take the clicks.
                for (id, style) in targets {
                    div {
                        key: "hit-{id}",
                        class: "absolute cursor-pointer rounded-full",
                        style: "{style}",
                        onclick: move |_| {
                            // Read into a local before writing: a borrow held
                            // across the write panics.
                            let was = selected.peek().clone();
                            let next = if was.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
                            if next != was {
                                selected.set(next);
                            }
                        },
                    }
                }
            }
        }
        if let Some(faked) = faked {
            p { class: "mt-1 text-xs text-amber-400", "{faked}" }
        }
        if let Some(hidden) = hidden {
            p { class: "mt-1 text-xs text-neutral-500", "{hidden}" }
        }
        match about {
            Some(Details { first, lines }) => rsx! {
                div { class: "mt-2 flex flex-col gap-0.5",
                    p { class: "text-xs text-neutral-200", "{first}" }
                    for (line, flagged) in lines {
                        if flagged {
                            p { class: "text-xs text-amber-400", "\u{26a0} {line}" }
                        } else {
                            p { class: "text-xs text-neutral-400", "{line}" }
                        }
                    }
                    p { class: "text-xs text-neutral-500", "Click it again to clear." }
                }
            },
            None => rsx! {
                p { class: "mt-2 text-xs text-neutral-500", "Click a node to see where its media goes and comes from." }
            },
        }
        div { class: "mt-2 flex flex-row flex-wrap items-center gap-4 text-xs text-neutral-400",
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "h-2.5 w-2.5 shrink-0 border border-neutral-300 bg-neutral-700" }
                span { "relay" }
            }
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "h-2.5 w-2.5 shrink-0 rounded-full bg-neutral-600" }
                span { "person" }
            }
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "h-2.5 w-2.5 shrink-0 rounded-full border-2 border-host bg-neutral-600" }
                span { "can host" }
            }
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "h-[2px] w-6 shrink-0 bg-neutral-100" }
                span { "media travelling" }
            }
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "flex h-[2px] w-6 shrink-0 flex-row bg-neutral-400",
                    div { class: "ml-[2px] h-[2px] w-[6px] bg-white" }
                    div { class: "ml-[10px] h-[2px] w-[6px] bg-white" }
                }
                span { "moving dashes: which way" }
            }
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "h-px w-6 shrink-0 bg-neutral-600" }
                span { "grey: connected, nothing travelling" }
            }
            div { class: "flex flex-row items-center gap-1.5",
                div { class: "h-0 w-6 shrink-0 border-t border-dashed border-neutral-600" }
                span { "dashed: assumed" }
            }
            if backed {
                div { class: "flex flex-row items-center gap-1.5",
                    div { class: "flex h-2.5 w-2.5 shrink-0 items-center justify-center border border-neutral-300 bg-neutral-700",
                        div { class: "h-1 w-1 border border-neutral-300" }
                    }
                    span { "backup relay" }
                }
            }
            if lonely {
                div { class: "flex flex-row items-center gap-1.5",
                    div { class: "h-2.5 w-2.5 shrink-0 border border-dashed border-neutral-500 bg-neutral-800" }
                    span { "relay nobody reaches" }
                }
            }
            // The badges, in the log's words. Inline SVG with plain colours,
            // the map's own, so no theme token is needed for them.
            if judged {
                div { class: "flex flex-row items-center gap-1.5",
                    span { "as seen from here:" }
                    for (health, word) in [Health::Good, Health::Held, Health::Sluggish, Health::Unknown].map(|health| (health, health.word())) {
                        div { key: "{word}", class: "flex flex-row items-center gap-1",
                            HealthMark { health }
                            span { "{word}" }
                        }
                    }
                }
            }
            // Freezes the dashes: the map is then the still picture, and
            // nothing wakes the window between changes.
            div {
                class: "flex cursor-pointer flex-row items-center gap-1.5 text-neutral-300",
                onclick: move |_| {
                    let next = !*animate.peek();
                    animate.set(next);
                    tracing::info!("room map animation {}", if next { "on" } else { "off" });
                    Settings::update(move |settings| settings.animate_map = Some(next));
                },
                div {
                    class: if animate() {
                        "h-3 w-3 shrink-0 rounded-sm border border-blue-500 bg-blue-600"
                    } else {
                        "h-3 w-3 shrink-0 rounded-sm border border-neutral-500 bg-neutral-900"
                    },
                }
                span { "Animate" }
            }
        }
    }
}

/// A badge's shape at legend size, as the map draws it.
#[component]
fn HealthMark(health: Health) -> Element {
    let ink = health_colour(health);
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "10",
            height: "10",
            view_box: "0 0 10 10",
            match shape(health) {
                Shape::Disc => rsx! { circle { cx: "5", cy: "5", r: "4.5", fill: "{ink}" } },
                Shape::HalfDisc => rsx! {
                    path { d: "M0.5 5A4.5 4.5 0 0 0 9.5 5Z", fill: "{ink}" }
                    circle { cx: "5", cy: "5", r: "4", fill: "none", stroke: "{ink}", stroke_width: "1" }
                },
                Shape::Triangle => rsx! { path { d: "M5 0.5L8.9 7.25L1.1 7.25Z", fill: "{ink}" } },
                Shape::Ring => rsx! { circle { cx: "5", cy: "5", r: "4", fill: "none", stroke: "{ink}", stroke_width: "1" } },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lone_person_outside_a_room_has_no_relay() {
        let local = PeerStats::default();
        let web = gather(&"a".repeat(64), &local, &[]);
        assert_eq!(web.nodes.len(), 1);
        assert!(web.nodes[0].me && web.edges.is_empty());
    }

    #[test]
    fn a_direct_call_has_no_line_until_their_media_arrives() {
        let (me, them) = ("b".repeat(64), "a".repeat(64));
        let roster = vec![(them, Arc::new(PeerStats::default()))];
        let web = gather(&me, &PeerStats::default(), &roster);
        assert_eq!(web.nodes.len(), 2);
        assert!(web.edges.is_empty());
    }

    #[test]
    fn the_details_say_where_media_goes_and_comes_from() {
        let web = web_layout::fake(6, 1, 0);
        let me = web.nodes.iter().position(|node| node.me).unwrap();
        let about = details(&web, me);
        assert!(about.first.starts_with("Participant: You"), "{}", about.first);
        assert!(about.lines.iter().any(|(line, _)| line.starts_with("sends to ")), "{:?}", about.lines);
        assert!(about.lines.iter().any(|(line, _)| line.starts_with("receives from ")), "{:?}", about.lines);
        let relay = web.index_of("relay-00").unwrap();
        let about = details(&web, relay);
        assert!(about.first.starts_with("Relay: Relay 1"));
        assert!(about.lines.iter().any(|(line, _)| line.starts_with("carries ")), "{:?}", about.lines);
    }

    #[test]
    fn a_disagreement_is_a_flagged_line() {
        let web = web_layout::fake(12, 2, 0);
        let flagged: Vec<String> = (0..web.nodes.len())
            .flat_map(|at| details(&web, at).lines)
            .filter(|(_, flagged)| *flagged)
            .map(|(line, _)| line)
            .collect();
        assert!(flagged.iter().any(|line| line.starts_with("says it sends via the relay; ") && line.contains("arrive first through Person 1")), "{flagged:?}");
    }

    #[test]
    fn selecting_dims_what_is_off_their_paths() {
        let web = web_layout::fake(20, 3, 0);
        let places = web_layout::layout(&web, None);
        let shown = web_layout::shown_edges(&web, None);
        let plain = drawing_of(&web, &places, &shown, None, true);
        assert!(plain.dots.iter().all(|dot| !dot.dim) && plain.lines.iter().all(|line| !line.dim));
        let me = web.nodes.iter().position(|node| node.me).unwrap();
        let chosen = drawing_of(&web, &places, &shown, Some(me), true);
        assert!(!chosen.dots[me].dim);
        assert!(chosen.dots.iter().any(|dot| dot.dim), "someone is off our paths");
        assert!(chosen.lines.iter().any(|line| line.dim) && chosen.lines.iter().any(|line| !line.dim));
        // Every line of ours stays strong.
        assert!(chosen.lines.iter().filter(|line| line.a == me || line.b == me).all(|line| !line.dim));
        // Only what stays lit moves.
        assert!(chosen.lines.iter().any(|line| line.moving));
        assert!(chosen.lines.iter().filter(|line| line.dim).all(|line| !line.moving));
    }

    #[test]
    fn a_relay_nobody_reaches_is_lonely() {
        let people = vec![web::Person { id: "a".repeat(64), me: true, via: Some(crate::net::arrival::Sending::Relay), ..web::Person::default() }];
        let relays = vec![
            web::Relay { id: web::RELAY_ID.to_string(), name: None },
            web::Relay { id: "spare".to_string(), name: None },
        ];
        let web = web::build(&people, &relays, Some(web::RELAY_ID));
        let places = web_layout::layout(&web, None);
        let drawing = drawing_of(&web, &places, &web_layout::shown_edges(&web, None), None, true);
        let lonely: Vec<&str> = web.nodes.iter().zip(&drawing.dots).filter(|(_, dot)| dot.lonely).map(|(node, _)| node.id.as_str()).collect();
        assert_eq!(lonely, ["spare"]);
    }

    #[test]
    fn a_drawing_paints_once_per_change() {
        let web = web_layout::fake(30, 3, 0);
        let places = web_layout::layout(&web, None);
        let dot = |(node, place): (&web::Node, &Place)| Dot {
            kind: node.kind,
            can_host: node.can_host,
            me: node.me,
            place: *place,
            dim: false,
            lonely: false,
            health: None,
        };
        let line = |a, b, state, forth, back, moving| Line { a, b, state, bow: 0.05, forth, back, dim: false, moving };
        let drawing = Drawing {
            dots: web.nodes.iter().zip(&places).map(dot).collect(),
            lines: vec![
                // One way, still.
                line(0, 1, State::Flowing, 1, 0, false),
                // Both ways, busier one way: another width, under dashes.
                line(1, 2, State::Flowing, 1, 30, true),
                line(1, 3, State::Assumed, 0, 0, false),
                line(2, 3, State::Held, 0, 0, false),
            ],
            selected: Some(1),
        };
        let (lines, nodes) = draw(&drawing, 400, 300, 2.0);
        // Four looks (held, assumed, two carrying), every node filled and
        // outlined, and the selection.
        assert_eq!(lines.commands.len(), 4);
        assert_eq!(nodes.commands.len(), 2 * drawing.dots.len() + 1);
        // A degenerate box paints nothing that could go wrong.
        let _ = draw(&drawing, 0, 0, 1.0);
    }

    #[test]
    fn each_verdict_has_its_own_colour_and_shape() {
        let all = [Health::Good, Health::Held, Health::Sluggish, Health::Unknown];
        let looks: Vec<(&str, Shape)> = all.iter().map(|&health| (health_colour(health), shape(health))).collect();
        assert_eq!(
            looks,
            [
                (colour::GOOD, Shape::Disc),
                (colour::HELD, Shape::HalfDisc),
                (colour::POOR, Shape::Triangle),
                (colour::UNKNOWN, Shape::Ring),
            ]
        );
    }

    #[test]
    fn each_reason_has_its_sentence() {
        let cases = [
            (Health::Good, Why::OwnRtt, "Our own connection to it answers quickly."),
            (Health::Held, Why::OwnRtt, "Our own connection to it is slow to answer."),
            (Health::Sluggish, Why::OwnRtt, "Our connection to it is very slow while another of ours is fast, so the trouble is likely there."),
            (Health::Held, Why::OwnLoss, "Some of what we send to it is lost. That can be our own connection too."),
            (Health::Sluggish, Why::Reports, "4 of 6 streams people receive through it are poor, and not because of any one person."),
            (Health::Held, Why::Reports, "4 of 6 streams people receive through it are held back, and not because of any one person."),
            (Health::Good, Why::Reports, "The 6 streams people receive through it look fine."),
            (Health::Held, Why::HereOnly, "Our own connection to it is very slow, but everyone receiving through it sees no trouble: likely slow from here only."),
            (Health::Held, Why::Ours, "Every connection of ours is slow, so this is likely our own connection, not it."),
            (Health::Unknown, Why::None, "Nothing to judge it by yet: no connection of ours to it, and too few reports through it."),
        ];
        for (health, why, said) in cases {
            assert_eq!(reason(health, why, 6, 4), said, "{health:?} {why:?}");
        }
    }

    fn judged(shown: Health, raw: Health, session: Option<health::Session>) -> health::Shown {
        health::Shown { node: health::Node::Relay, shown, raw, why: Why::OwnRtt, session, views: 0, bad: 0 }
    }

    #[test]
    fn the_readout_says_the_verdict_the_figures_and_what_is_coming() {
        let session = |rtt_ms, loss_pct, idle, carrier| Some(health::Session { rtt_ms, loss_pct, idle, carrier });
        let lines = health_lines(&judged(Health::Good, Health::Good, session(Some(40), Some(0), false, true)));
        assert_eq!(
            lines,
            [
                ("As seen from here: good.".to_string(), false),
                ("Our own connection to it answers quickly.".to_string(), false),
                ("Round trip about 40 ms \u{b7} loss on the way up under 1% \u{b7} carrying our media".to_string(), false),
            ]
        );
        let lines = health_lines(&judged(Health::Sluggish, Health::Good, session(Some(60), None, true, false)));
        assert_eq!(lines[0], ("As seen from here: sluggish.".to_string(), true));
        assert_eq!(lines[2].0, "Round trip about 60 ms \u{b7} loss on the way up not measured, we send it too little \u{b7} idle, keep-alives only");
        assert_eq!(lines[3].0, "Looks better now; shown as sluggish until that has lasted 10 seconds.");
        assert_eq!(figures(&judged(Health::Held, Health::Held, session(Some(300), Some(3), false, false))), "Round trip about 300 ms \u{b7} loss on the way up 3% \u{b7} not carrying our media");
        let lines = health_lines(&judged(Health::Held, Health::Held, None));
        assert_eq!(lines[0], ("As seen from here: held.".to_string(), true));
        assert_eq!(lines[2].0, "No connection of ours to it: judged only by what others receive through it.");
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn a_venue_with_a_verdict_says_it_first_and_people_without_one_do_not() {
        let web = web_layout::fake(12, 2, 0);
        let relay = web.index_of("relay-00").unwrap();
        let about = details(&web, relay);
        assert_eq!(about.lines[0], ("As seen from here: good.".to_string(), false));
        assert!(about.lines.iter().any(|(line, _)| line.starts_with("carries ")), "{:?}", about.lines);
        let me = web.nodes.iter().position(|node| node.me).unwrap();
        assert!(details(&web, me).lines.iter().all(|(line, _)| !line.starts_with("As seen from here")));
    }

    #[test]
    fn a_verdict_changes_the_picture_and_a_figure_does_not() {
        let web = web_layout::fake(12, 2, 0);
        let places = web_layout::layout(&web, None);
        let shown = web_layout::shown_edges(&web, None);
        let relay = web.index_of("relay-00").unwrap();
        let with = |health: health::Shown| {
            let mut web = web.clone();
            web.nodes[relay].health = Some(health);
            web
        };
        let fast = with(judged(Health::Good, Health::Good, Some(health::Session { rtt_ms: Some(40), loss_pct: None, idle: false, carrier: true })));
        let slower = with(judged(Health::Good, Health::Good, Some(health::Session { rtt_ms: Some(120), loss_pct: None, idle: false, carrier: true })));
        let held = with(judged(Health::Held, Health::Held, Some(health::Session { rtt_ms: Some(300), loss_pct: None, idle: false, carrier: true })));
        assert_ne!(fast, slower, "the readout is rendered again");
        let drawn = |web: &web::Web| drawing_of(web, &places, &shown, None, true);
        // As the component does it: the generation moves only when the
        // drawing differs.
        let mut canvas = Canvas::default();
        let mut show = |drawing: Drawing| {
            if canvas.drawing != drawing {
                canvas.drawing = drawing;
                canvas.generation += 1;
            }
            canvas.generation
        };
        let first = show(drawn(&fast));
        assert_eq!(show(drawn(&slower)), first);
        assert_eq!(show(drawn(&held)), first + 1);
    }

    #[test]
    fn a_badge_follows_its_node_and_the_selection_ring() {
        let web = web_layout::fake(30, 3, 0);
        let places = web_layout::layout(&web, None);
        let mut drawing = drawing_of(&web, &places, &web_layout::shown_edges(&web, None), None, true);
        for dot in &mut drawing.dots {
            dot.health = None;
        }
        let plain = draw(&drawing, 400, 300, 2.0).1.commands.len();
        // Each shape's commands after its disc of background.
        for (health, shapes) in [(Health::Good, 1), (Health::Held, 2), (Health::Sluggish, 1), (Health::Unknown, 1)] {
            let mut badged = drawing.clone();
            badged.dots[1].health = Some(health);
            badged.selected = Some(1);
            let mut ringed = drawing.clone();
            ringed.selected = Some(1);
            let (_, nodes) = draw(&badged, 400, 300, 2.0);
            let (_, without) = draw(&ringed, 400, 300, 2.0);
            assert_eq!(nodes.commands.len(), plain + 1 + 1 + shapes, "{health:?}");
            // Node 0, node 1 and its ring as before; then the badge, then the rest.
            let before = 2 + 2 + 1;
            assert_eq!(nodes.commands[..before], without.commands[..before]);
            assert_eq!(nodes.commands[before + 1 + shapes..], without.commands[before..]);
        }
    }

    #[test]
    fn a_frame_is_the_cached_layers_with_the_dashes_between() {
        let web = web_layout::fake(6, 1, 0);
        let places = web_layout::layout(&web, None);
        let shown = web_layout::shown_edges(&web, None);
        let drawing = drawing_of(&web, &places, &shown, None, true);
        assert!(drawing.moves());
        let canvas = Rc::new(RefCell::new(Canvas { generation: 1, drawing }));
        let mut paint = MapPaint::new(canvas.clone(), None);
        let first = paint.scene_at(400, 400, 2.0, Instant::now());
        let (lines, nodes) = draw(&canvas.borrow().drawing, 400, 400, 2.0);
        // Lines, then one or two dash widths (lone lanes and paired ones),
        // then nodes.
        let dashed = first.commands.len() - lines.commands.len() - nodes.commands.len();
        assert!((1..=4).contains(&dashed), "{dashed}");
        assert_eq!(first.commands[..lines.commands.len()], lines.commands[..]);
        assert_eq!(first.commands[first.commands.len() - nodes.commands.len()..], nodes.commands[..]);
        // The dash layer moves with time and nothing else does.
        let later = dash_layer(&canvas.borrow().drawing, 400, 400, 2.0, 5.0);
        let sooner = dash_layer(&canvas.borrow().drawing, 400, 400, 2.0, 0.0);
        assert_ne!(later, sooner);
        assert_eq!(dash_layer(&canvas.borrow().drawing, 400, 400, 2.0, web_layout::DASH_PERIOD).commands.len(), sooner.commands.len());

        // With the switch off nothing moves, and a paint is the still layers.
        let still = drawing_of(&web, &places, &shown, None, false);
        assert!(!still.moves() && still.lines.iter().all(|line| !line.moving));
        assert!(dash_layer(&still, 400, 400, 2.0, 3.0).commands.is_empty());
        *canvas.borrow_mut() = Canvas { generation: 2, drawing: still };
        let frozen = paint.scene_at(400, 400, 2.0, Instant::now());
        let (lines, nodes) = draw(&canvas.borrow().drawing, 400, 400, 2.0);
        assert_eq!(frozen.commands.len(), lines.commands.len() + nodes.commands.len());
        assert_eq!(paint.scene_at(400, 400, 2.0, Instant::now() + Duration::from_secs(3)), frozen);
    }

    #[test]
    fn redraws_are_asked_for_only_while_something_moves_on_screen() {
        let web = web_layout::fake(6, 1, 0);
        let places = web_layout::layout(&web, None);
        let shown = web_layout::shown_edges(&web, None);
        let moving = drawing_of(&web, &places, &shown, None, true);
        let still = drawing_of(&web, &places, &shown, None, false);
        assert!(moving.moves() && !still.moves());
        let canvas = Rc::new(RefCell::new(Canvas { generation: 1, drawing: moving.clone() }));
        let mut paint = MapPaint::new(canvas.clone(), None);
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);

        // Never painted (measuring 0x0, or not yet laid out): no redraws.
        assert!(!paint.animating_at(start));
        // The first paint asks for the next itself, and from then on blitz
        // is asked, frame after frame, at whatever rate it paints.
        assert!(paint.paint_at(400, 400, 2.0, at(0)).1);
        for frame in 1..=10 {
            assert!(paint.animating_at(at(frame * 16)));
            assert!(!paint.paint_at(400, 400, 2.0, at(frame * 16)).1, "no second ask while running");
        }
        // A slow frame, at a degraded 20 fps, does not stop it.
        assert!(paint.animating_at(at(160 + 50)));

        // Not painted for a while (blitz skips a 0x0 widget): it stops asking,
        // and the paint that brings it back asks for the next.
        assert!(!paint.animating_at(at(160) + STALE));
        assert!(paint.paint_at(400, 400, 2.0, at(2_000)).1);
        assert!(paint.animating_at(at(2_016)));

        // The switch off: nothing moves, nothing is asked for, painted or not.
        canvas.borrow_mut().drawing = still;
        assert!(!paint.animating_at(at(2_016)));
        assert!(!paint.paint_at(400, 400, 2.0, at(2_016)).1);
        assert!(!paint.animating_at(at(2_032)));

        // Nothing travelling (no line carries): the same.
        let mut quiet = moving.clone();
        for line in &mut quiet.lines {
            line.moving = false;
        }
        canvas.borrow_mut().drawing = quiet;
        assert!(!paint.animating_at(at(2_032)) && !paint.paint_at(400, 400, 2.0, at(2_032)).1);

        // Moving again: the next paint restarts it.
        canvas.borrow_mut().drawing = moving;
        assert!(paint.paint_at(400, 400, 2.0, at(5_000)).1);
        assert!(paint.animating_at(at(5_016)));
        // While the component is rendering it holds the canvas: no answer
        // but no, rather than a panic.
        let held = canvas.borrow_mut();
        assert!(!paint.animating_at(at(5_016)));
        drop(held);
    }

    /// Everything the map says of a node, and what the label over it says.
    fn said_of(web: &web::Web, at: usize) -> Vec<String> {
        let about = details(web, at);
        let mut said = vec![label(&web.nodes[at]), about.first];
        said.extend(about.lines.into_iter().map(|(line, _)| line));
        said
    }

    #[test]
    fn a_backup_is_named_by_its_tag_and_never_a_link() {
        let web = web_layout::fake_with(12, 1, 2, 0);
        let at = web.index_of("relay:b0c00001").unwrap();
        assert_eq!(label(&web.nodes[at]), "backup b0c00001");
        let about = details(&web, at);
        assert_eq!(about.first, "Backup relay: backup b0c00001");
        // Its verdict first, as any node's, then who uses it.
        assert_eq!(about.lines[0], ("As seen from here: good.".to_string(), false));
        assert!(about.lines.iter().any(|(line, _)| line.ends_with("hold a session to it, 0 send through it")), "{:?}", about.lines);
        for phase in [0, 12] {
            let web = web_layout::fake_with(12, 1, 2, phase);
            let tags: Vec<&str> = web.nodes.iter().filter(|node| node.kind == Kind::Backup).map(|node| node.id.as_str()).collect();
            assert_eq!(tags.len(), 2);
            for at in 0..web.nodes.len() {
                for text in said_of(&web, at) {
                    assert!(!text.contains("://") && !text.contains("jwt") && !text.contains('?'), "{text}");
                    assert!(tags.iter().all(|tag| !text.contains(tag)), "said by its tag, not as one: {text}");
                }
            }
        }
    }

    #[test]
    fn who_holds_and_sends_through_a_backup_is_counted() {
        let web = web_layout::fake_with(12, 1, 2, 12);
        let at = web.index_of("relay:b0c00001").unwrap();
        let line = backup_line(&web, at);
        // Eleven left (the older build cannot follow), all holding it, and
        // all but those whose media goes through a host sending to it.
        let sending = web.nodes.iter().filter(|node| node.says == Some(at)).count();
        assert!(sending > 1);
        assert_eq!(line, format!("11 hold a session to it, {sending} send through it"));
    }

    #[test]
    fn a_main_relay_nobody_reaches_says_which_backup_took_over() {
        let fallen = web_layout::fake_with(12, 1, 2, 12);
        let relay = fallen.index_of("relay-00").unwrap();
        let about = details(&fallen, relay);
        assert!(about.lines.contains(&("Nobody reaches it now; media goes through backup b0c00001.".to_string(), true)), "{:?}", about.lines);
        // Not while it carries, and not for a relay nobody reaches with no
        // backup carrying.
        let steady = web_layout::fake_with(12, 1, 2, 0);
        assert!(details(&steady, steady.index_of("relay-00").unwrap()).lines.iter().all(|(line, _)| !line.starts_with("Nobody reaches")));
        let people = vec![web::Person { id: "a".repeat(64), me: true, via: Some(crate::net::arrival::Sending::Relay), ..web::Person::default() }];
        let relays = vec![web::Relay { id: web::RELAY_ID.to_string(), name: None }, web::Relay { id: "spare".to_string(), name: None }];
        let web = web::build(&people, &relays, Some(web::RELAY_ID));
        assert_eq!(nobody_reaches(&web, web.index_of("spare").unwrap()), None);
    }

    #[test]
    fn a_backup_is_a_relay_framed_twice_and_in_the_legend() {
        let web = web_layout::fake_with(12, 1, 1, 0);
        let places = web_layout::layout(&web, None);
        let drawing = drawing_of(&web, &places, &web_layout::shown_edges(&web, None), None, true);
        assert!(drawing.has_backup());
        let at = web.index_of("relay:b0c00001").unwrap();
        assert!(!drawing.dots[at].lonely, "held by people, so reached");
        // Its square drawn as a relay's, with one more frame.
        let mut plain = drawing.clone();
        for dot in &mut plain.dots {
            dot.health = None;
        }
        let mut relay = plain.clone();
        relay.dots[at].kind = Kind::Relay;
        assert_eq!(draw(&plain, 400, 400, 2.0).1.commands.len(), draw(&relay, 400, 400, 2.0).1.commands.len() + 1);
        // No backups, no legend entry.
        let web = web_layout::fake(12, 1, 0);
        let places = web_layout::layout(&web, None);
        assert!(!drawing_of(&web, &places, &web_layout::shown_edges(&web, None), None, true).has_backup());
    }

    /// `text` with every number that has a fraction or an exponent rounded
    /// to nine places, and quoted strings left alone (an id's hex can read
    /// as a number). The layout's sines and cosines come from the system's
    /// maths library, which need not agree to the last bit on every
    /// platform CI runs on; nine places is far below anything drawn.
    fn rounded(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        while at < chars.len() {
            let c = chars[at];
            if c == '"' {
                let start = at;
                at += 1;
                while at < chars.len() && chars[at] != '"' {
                    at += if chars[at] == '\\' { 2 } else { 1 };
                }
                at = (at + 1).min(chars.len());
                out.extend(&chars[start..at]);
            } else if c.is_alphabetic() || c == '_' {
                while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                    out.push(chars[at]);
                    at += 1;
                }
            } else if c.is_ascii_digit() || (c == '-' && chars.get(at + 1).is_some_and(char::is_ascii_digit)) {
                let start = at;
                at += 1;
                while at < chars.len()
                    && (chars[at].is_ascii_digit() || chars[at] == '.' || chars[at] == 'e' || (chars[at] == '-' && chars[at - 1] == 'e'))
                {
                    at += 1;
                }
                let number: String = chars[start..at].iter().collect();
                match number.parse::<f64>() {
                    Ok(value) if number.contains(['.', 'e']) => {
                        let shown = format!("{value:.9}");
                        out.push_str(if shown == "-0.000000000" { "0.000000000" } else { &shown });
                    }
                    _ => out.push_str(&number),
                }
            } else {
                out.push(c);
                at += 1;
            }
        }
        out
    }

    /// The made-up rooms without backup relays, laid out and drawn, pinned
    /// to a digest: drawing backups must change nothing for a room without
    /// any. A deliberate change to the layout or the fake room changes it;
    /// then check the picture by eye and take the new digest from the
    /// failure.
    #[test]
    fn a_room_without_backups_draws_as_it_always_has() {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        for participants in [1, 2, 5, 20, 100] {
            for relays in [0, 1, 5, 50] {
                let web = web_layout::fake(participants, relays, 0);
                let me = web.nodes.iter().position(|node| node.me);
                for chosen in [None, me] {
                    let id = chosen.map(|at| web.nodes[at].id.clone());
                    let places = web_layout::layout(&web, id.as_deref());
                    let shown = web_layout::shown_edges(&web, id.as_deref());
                    let drawing = drawing_of(&web, &places, &shown, chosen, true);
                    let text = format!("{:?}", (&web, &places, &shown, &drawing));
                    hasher.update(rounded(&text).as_bytes());
                }
            }
        }
        let digest: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(digest, "329445f074094a52fe69fd40e3aba86d6c6d11bb402c7b56acffdeaab4aa89ee");
    }

    #[test]
    fn rounding_leaves_strings_and_whole_numbers_alone() {
        assert_eq!(rounded(r#"Place { x: 0.1234567891234, y: -1e-12, n: 7, id: "9e37.5" }"#), r#"Place { x: 0.123456789, y: 0.000000000, n: 7, id: "9e37.5" }"#);
        assert_eq!(rounded("relay_2: 3.5e2"), "relay_2: 350.000000000");
    }

    #[test]
    fn the_drift_is_wall_time_so_frame_rate_does_not_change_it() {
        let web = web_layout::fake(6, 1, 0);
        let places = web_layout::layout(&web, None);
        let shown = web_layout::shown_edges(&web, None);
        let drawing = drawing_of(&web, &places, &shown, None, true);
        let canvas = Rc::new(RefCell::new(Canvas { generation: 1, drawing }));
        let start = Instant::now();
        // One painter at 60 fps, one at 20, one that drops frames: at the
        // same moment all three paint the same picture.
        let mut painters: Vec<(MapPaint, u64)> = [16u64, 50, 117]
            .into_iter()
            .map(|step| {
                let mut paint = MapPaint::new(canvas.clone(), None);
                paint.began = start;
                (paint, step)
            })
            .collect();
        for (paint, step) in &mut painters {
            let mut ms = 0;
            while ms < 1_000 {
                let _ = paint.paint_at(400, 400, 2.0, start + Duration::from_millis(ms));
                ms += *step;
            }
        }
        let then = start + Duration::from_millis(1_234);
        let scenes: Vec<Scene> = painters.iter_mut().map(|(paint, _)| paint.scene_at(400, 400, 2.0, then)).collect();
        assert!(scenes.windows(2).all(|pair| pair[0] == pair[1]));
    }
}
