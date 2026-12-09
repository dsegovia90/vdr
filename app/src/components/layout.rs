//! How the call's video cards are arranged: rows that hug the middle.
//!
//! **Flex, not grid.** A grid gives every card a cell, and a card narrower than
//! its cell leaves a gap on both sides, so neighbours drift apart. In a
//! wrapping flex row centred with `justify-center`, each card is its own width
//! and the row closes up around the middle: small gaps between cards, the
//! spare space at the window's edges. A short last row centres itself too.
//!
//! What flex cannot do on its own is end a row after exactly N cards, so the
//! page puts a zero-height, full-width **line break** between cards wherever a
//! row should end. Which breaks show depends on the window's width, and is
//! decided by breakpoint classes, the only place the width is known.
//!
//! The table, by people on screen (you included) and window width:
//!
//! | Tiles | Narrow  | `md` (≥768 px) | `xl` (≥1280 px) |
//! |-------|---------|----------------|-----------------|
//! | 1     | 1       | 1              | 1               |
//! | 2     | 1       | 2              | 2               |
//! | 3     | 1       | 2              | 3               |
//! | 4     | 1       | 2              | 2 (2×2 beats 3+1) |
//! | 5–6   | 2       | 2              | 3               |
//! | 7–8   | 2       | 3              | 3               |
//! | 9     | 2       | 3              | 3               |
//! | 10+   | 3       | 3              | 3               |
//!
//! From five up there is never a single column: in a narrow window that would
//! stack them into slivers.
//!
//! **Grouped by subroom, the table holds per arrangement, not per count.** Each
//! subroom is its own run of rows under a label, so a group's last row can end
//! early: two in a subroom and one in main is two rows at `xl`, where three
//! ungrouped tiles are one. The columns still come from the total, so every
//! card has the same size; the rows and labels are counted from the groups.
//! With one group and no labels this is exactly the table above.
//!
//! **Share mode.** Let *here* be the shares whose sharer is in my room, our
//! own included. If *here* is empty, the page is the grouped rows above, and
//! a share from another room is one more card after its sharer's camera,
//! dimmed with that group. If *here* is not empty, the shares in it fill the
//! area above a strip, split equally ([`share_grid`]); the strip along the
//! bottom holds every camera, my room's first, then everyone else's cameras
//! and shares, each dimmed as their group is ([`strip`]). Group labels are
//! hidden. **Both modes are one keyed list in one container**: switching
//! changes classes and order, never parents, so no card remounts.
//!
//! **Every class here is a whole literal.** Tailwind finds classes by scanning
//! the source, so one assembled with `format!` would never get a rule, and
//! would look exactly like a layout this renderer does not support. The
//! numbers that vary go through the container's inline `style` as custom
//! properties instead, which Stylo reads directly and [`TILE`] divides by.
//!
//! **With the transcript open, the breakpoints move by its width.** The
//! panel sits inside the container, out of flow, and the container leaves
//! room for it with padding, so every card's percentage shrinks with it. But
//! the columns are chosen by the window's width, not the container's: blitz
//! has no container queries (its `query_container_size` returns nothing).
//! So [`TILE_PANEL`] and the panel's line breaks are [`TILE`] and the plain
//! ones with `md:` and `xl:` moved up by [`PANEL_PX`], as whole literals; a
//! test holds the two tables to each other.
//!
//! **Compact view** is not a table of breakpoints. It shows only my room,
//! edge to edge, in a window that is often small and oddly shaped, and the
//! best rows and columns depend on that shape. So the area is measured (a
//! widget is told its size on every paint, `measure.rs`), the boxes are
//! worked out here in device pixels ([`compact`]), and each card is placed
//! absolutely with an inline `style` ([`compact_style`]). The cards and
//! labels of the rows mode are all still there, hidden by class, so the
//! switch never mounts or unmounts one ([`CompactView`] is the switch).

use std::collections::BTreeMap;

use crate::subrooms::room_order;

/// The container the cards wrap inside.
/// `relative` so the transcript panel can sit inside it; nothing else here
/// is placed against it.
pub(super) const CONTAINER: &str =
    "relative flex w-full min-h-0 flex-1 flex-row flex-wrap content-center justify-center gap-x-3";

/// The container with the transcript open: the right padding is the
/// panel's width and the gap before it, [`PANEL_PX`].
pub(super) const CONTAINER_PANEL: &str =
    "relative flex w-full min-h-0 flex-1 flex-row flex-wrap content-center justify-center gap-x-3 pr-[336px]";

/// What the open transcript takes from the cards' width, in pixels: its
/// `w-80` and a `gap-4`. The padding above and the breakpoints below must
/// change with it. Only the tests read it.
#[cfg(test)]
const PANEL_PX: usize = 336;

/// Columns at each width: narrow, `md`, `xl`, from the total number of tiles.
pub(super) fn columns(tiles: usize) -> [usize; 3] {
    match tiles {
        0 | 1 => [1, 1, 1],
        2 => [1, 2, 2],
        3 => [1, 2, 3],
        4 => [1, 2, 2],
        5 | 6 => [2, 2, 3],
        7..=9 => [2, 3, 3],
        _ => [3, 3, 3],
    }
}

/// Every card's classes, whatever the arrangement; [`sizing`] supplies the
/// numbers.
///
/// The height is one row's share of what the labels leave, less the 12px of
/// vertical margin each card carries (`my-1.5`, standing in for a row gap,
/// which a line break would otherwise double). The width follows from
/// `aspect-video`, capped at one column's share less the `gap-x-3`s, and a
/// capped card is narrower than 16:9: the video's sides are cropped to fit
/// (`camera/paint/fit.rs`).
pub(super) const TILE: &str = "relative my-1.5 aspect-video h-[calc((100%-var(--labels)*24px)/var(--rows-n)-12px)] md:h-[calc((100%-var(--labels)*24px)/var(--rows-md)-12px)] xl:h-[calc((100%-var(--labels)*24px)/var(--rows-xl)-12px)] max-w-[calc((100%-(var(--cols-n)-1)*12px)/var(--cols-n))] md:max-w-[calc((100%-(var(--cols-md)-1)*12px)/var(--cols-md))] xl:max-w-[calc((100%-(var(--cols-xl)-1)*12px)/var(--cols-xl))]";

/// [`TILE`] with the transcript open: `md:` is `min-[1104px]:` and `xl:` is
/// `min-[1616px]:`, each moved up by [`PANEL_PX`].
pub(super) const TILE_PANEL: &str = "relative my-1.5 aspect-video h-[calc((100%-var(--labels)*24px)/var(--rows-n)-12px)] min-[1104px]:h-[calc((100%-var(--labels)*24px)/var(--rows-md)-12px)] min-[1616px]:h-[calc((100%-var(--labels)*24px)/var(--rows-xl)-12px)] max-w-[calc((100%-(var(--cols-n)-1)*12px)/var(--cols-n))] min-[1104px]:max-w-[calc((100%-(var(--cols-md)-1)*12px)/var(--cols-md))] min-[1616px]:max-w-[calc((100%-(var(--cols-xl)-1)*12px)/var(--cols-xl))]";

/// A label row's height in pixels: `h-6`, and the `24px` in [`TILE`]. The
/// three must change together, or rows and labels stop adding up to the area
/// and `content-center` spills the excess past both edges. Only the tests
/// read it, to hold the two classes to it.
#[cfg(test)]
const LABEL_PX: usize = 24;

/// A subroom's label row, full width so it also ends the row before it.
/// Names come off the wire, hence `truncate`.
pub(super) const LABEL: &str = "basis-full h-6 truncate px-1 text-center text-xs leading-6 text-neutral-400";

/// The label of the group we are in, brighter, so you can see where you are.
pub(super) const LABEL_MINE: &str = "basis-full h-6 truncate px-1 text-center text-xs leading-6 text-neutral-200";

/// The strip's height with its margin, in rem: the `8rem` in [`SHARE`] and
/// [`STRIP`]. The three must change together, as [`LABEL_PX`] and its
/// classes must. Only the tests read it.
#[cfg(test)]
const STRIP_REM: usize = 8;

/// A share in my room, in share mode: one cell of the grid above the strip.
/// The height is a row's share of what the strip leaves, less the 12px margin
/// (`my-1.5`); the width a column's share less the `gap-x-3`s, and a pixel
/// more, so rounding can never push the last cell of a row onto the next. No
/// aspect ratio: the cell is whatever shape the grid gives it, and the screen
/// is fitted whole inside it.
pub(super) const SHARE: &str = "relative my-1.5 h-[calc((100%-8rem)/var(--share-rows)-12px)] w-[calc((100%-(var(--share-cols)-1)*12px)/var(--share-cols)-1px)]";

/// A card in the strip, in share mode: a camera, or a share from another room.
/// One row of 16:9 cards, narrowed (and cropped, `fit::card`) when too many
/// for the width; the pixel is the same rounding margin as [`SHARE`]'s.
pub(super) const STRIP: &str = "relative my-1.5 aspect-video h-[calc(8rem-12px)] max-w-[calc((100%-(var(--strip-n)-1)*12px)/var(--strip-n)-1px)]";

/// A group label in share mode: hidden, never removed, so the keyed list
/// keeps its shape across modes.
pub(super) const LABEL_HIDDEN: &str = "hidden";

/// The line break that ends the share grid, putting the strip on a row of its
/// own.
pub(super) const SHARE_BREAK: &str = "basis-full h-0";

/// A share, for deciding the mode: the room its sharer is in.
pub(super) struct Share<'a> {
    pub room: Option<&'a str>,
}

/// The shares in my room (`ours`), by index: what fills the area above the
/// strip. Empty is rows mode. Our own share is passed with our own room, so it
/// is always here.
pub(super) fn here(shares: &[Share], ours: Option<&str>) -> Vec<usize> {
    shares
        .iter()
        .enumerate()
        .filter(|(_, share)| share.room == ours)
        .map(|(index, _)| index)
        .collect()
}

/// The share grid for `n` shares, `(columns, rows)`: one whole, two side by
/// side, three or four as 2×2, five or six as 3×2, then three columns.
pub(super) fn share_grid(n: usize) -> (usize, usize) {
    match n {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 | 4 => (2, 2),
        n => (3, n.div_ceil(3)),
    }
}

/// The container's inline `style` in share mode: the numbers [`SHARE`] and
/// [`STRIP`] divide by. Never zero, as [`sizing`].
pub(super) fn share_sizing(grid: (usize, usize), strip: usize) -> String {
    let (cols, rows) = grid;
    format!(
        "--share-cols:{};--share-rows:{};--strip-n:{}",
        cols.max(1),
        rows.max(1),
        strip.max(1)
    )
}

/// The strip's cards in share mode, by index into the ids the groups were
/// built from: my room's cards first (its shares are in `here`, above, and
/// skipped), then every other group's, shares included, in group order.
pub(super) fn strip(groups: &[Group], ours: Option<&str>, here: &[usize]) -> Vec<usize> {
    let mine = groups.iter().filter(|group| group.room.as_deref() == ours);
    let others = groups.iter().filter(|group| group.room.as_deref() != ours);
    mine.chain(others)
        .flat_map(|group| group.members.iter().copied())
        .filter(|index| !here.contains(index))
        .collect()
}

/// One subroom's tiles: `None` is the main room. `members` index the ids the
/// groups were built from.
#[derive(Debug, PartialEq)]
pub(super) struct Group {
    pub room: Option<String>,
    pub members: Vec<usize>,
}

/// The tiles in `ids`, grouped by subroom: the main room first, then the
/// subrooms in the menu's order. Inside a group the order of `ids` is kept.
///
/// Someone missing from `rooms` -- a tile that has not sampled yet -- is in
/// the main room. Groups are built from members, so none is ever empty.
pub(super) fn groups(ids: &[&str], rooms: &BTreeMap<String, Option<String>>) -> Vec<Group> {
    let mut main = Vec::new();
    let mut subrooms: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, id) in ids.iter().enumerate() {
        match rooms.get(*id).and_then(Option::as_deref) {
            Some(room) => subrooms.entry(room).or_default().push(index),
            None => main.push(index),
        }
    }
    let mut subrooms: Vec<_> = subrooms.into_iter().collect();
    subrooms.sort_by(|(a, _), (b, _)| room_order(a).cmp(&room_order(b)));
    let main = (!main.is_empty()).then_some(Group { room: None, members: main });
    main.into_iter()
        .chain(subrooms.into_iter().map(|(room, members)| Group {
            room: Some(room.to_string()),
            members,
        }))
        .collect()
}

/// Rows at each width, every group starting a row of its own.
pub(super) fn rows(groups: &[Group], cols: [usize; 3]) -> [usize; 3] {
    cols.map(|cols| groups.iter().map(|group| group.members.len().div_ceil(cols)).sum())
}

/// The container's inline `style`: the numbers [`TILE`] divides by.
pub(super) fn sizing(rows: [usize; 3], cols: [usize; 3], labels: usize) -> String {
    // Never zero: a division by zero would invalidate the declaration, and
    // the card would lose its size.
    let [rn, rm, rx] = rows.map(|n| n.max(1));
    let [cn, cm, cx] = cols.map(|n| n.max(1));
    format!(
        "--rows-n:{rn};--rows-md:{rm};--rows-xl:{rx};--cols-n:{cn};--cols-md:{cm};--cols-xl:{cx};--labels:{labels}"
    )
}

/// The line break that goes after the card at `position` (1-based) of a group
/// of `count`, if a row ends there at any width; the classes show it only at
/// the widths where it does. None after a group's last card: the next group's
/// label, or the end of the area, ends that row. `panel`: the transcript is
/// open, and the breakpoints are [`TILE_PANEL`]'s.
pub(super) fn break_after(cols: [usize; 3], count: usize, position: usize, panel: bool) -> Option<&'static str> {
    if position == 0 || position >= count {
        return None;
    }
    let [narrow, md, xl] = cols.map(|cols| position.is_multiple_of(cols));
    if panel {
        return match (narrow, md, xl) {
            (true, true, true) => Some("basis-full h-0"),
            (true, true, false) => Some("basis-full h-0 min-[1616px]:hidden"),
            (true, false, true) => Some("basis-full h-0 min-[1104px]:hidden min-[1616px]:block"),
            (true, false, false) => Some("basis-full h-0 min-[1104px]:hidden"),
            (false, true, true) => Some("hidden min-[1104px]:block basis-full h-0"),
            (false, true, false) => Some("hidden min-[1104px]:block min-[1616px]:hidden basis-full h-0"),
            (false, false, true) => Some("hidden min-[1616px]:block basis-full h-0"),
            (false, false, false) => None,
        };
    }
    match (narrow, md, xl) {
        (true, true, true) => Some("basis-full h-0"),
        (true, true, false) => Some("basis-full h-0 xl:hidden"),
        (true, false, true) => Some("basis-full h-0 md:hidden xl:block"),
        (true, false, false) => Some("basis-full h-0 md:hidden"),
        (false, true, true) => Some("hidden md:block basis-full h-0"),
        (false, true, false) => Some("hidden md:block xl:hidden basis-full h-0"),
        (false, false, true) => Some("hidden xl:block basis-full h-0"),
        (false, false, false) => None,
    }
}

/// The area in compact view: no gaps, nothing in flow. Every card in it is
/// [`COMPACT`] or [`COMPACT_HIDDEN`], and the labels and line breaks are
/// hidden.
pub(super) const COMPACT_CONTAINER: &str = "relative w-full min-h-0 flex-1 overflow-hidden";

/// A card compact view shows: out of flow, placed by its inline `style`
/// ([`compact_style`]). Square, touching its neighbours.
pub(super) const COMPACT: &str = "absolute";

/// A card compact view does not show: someone outside my room, our own share,
/// our own camera unless asked for. Hidden, never removed: a tile samples its
/// person for the whole page (their room, their name), and our own tile is
/// where the page learns that we share.
pub(super) const COMPACT_HIDDEN: &str = "hidden";

/// The tile area as a widget is painted at it (`measure.rs`): device pixels,
/// and the scale back to CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// A box in whole CSS pixels from the area's top-left corner.
///
/// **Whole CSS pixels, so neighbours share one edge exactly.** Edges are
/// rounded once each, cumulatively ([`edge`]), and a box's width is the
/// difference of two of them, so one card's `left + width` is the next card's
/// `left` to the bit. Layout runs in CSS pixels (blitz multiplies by the scale
/// only to paint), and whole numbers survive its `f32` arithmetic at any
/// scale, where `x / 1.5` would not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What compact view lays out against before the area is first measured, or
/// while it measures nothing (a minimised window): a 16:9 stand-in, whose
/// boxes go out as percentages ([`compact_style`]), so the cards fill whatever
/// the area really is and none waits at 0x0 for a paint that never comes.
const STAND_IN: Rect = Rect { x: 0, y: 0, width: 1600, height: 900 };

/// The area to lay out in: measured, in CSS pixels, or [`STAND_IN`].
pub(super) fn bounds(area: Option<Area>) -> Rect {
    match measured(area) {
        Some((width, height)) => Rect { x: 0, y: 0, width, height },
        None => STAND_IN,
    }
}

/// The measured area in whole CSS pixels, when it is something.
fn measured(area: Option<Area>) -> Option<(u32, u32)> {
    let area = area?;
    if !area.scale.is_finite() || area.scale <= 0.0 {
        return None;
    }
    let css = |device: u32| (f64::from(device) / area.scale).floor() as u32;
    let (width, height) = (css(area.width), css(area.height));
    (width > 0 && height > 0).then_some((width, height))
}

/// A card's inline `style` in compact view: pixels once the area is measured,
/// percentages of [`STAND_IN`] until then.
pub(super) fn compact_style(rect: Rect, area: Option<Area>) -> String {
    if measured(area).is_some() {
        return format!(
            "left:{}px;top:{}px;width:{}px;height:{}px",
            rect.x, rect.y, rect.width, rect.height
        );
    }
    let across = |v: u32| f64::from(v) * 100.0 / f64::from(STAND_IN.width);
    let down = |v: u32| f64::from(v) * 100.0 / f64::from(STAND_IN.height);
    format!(
        "left:{}%;top:{}%;width:{}%;height:{}%",
        across(rect.x),
        down(rect.y),
        across(rect.width),
        down(rect.height)
    )
}

/// The `i`th of `n` edges across `length`, rounded to the nearest pixel.
/// Every box between two edges is built from these, never from a width, so
/// the rounding never adds up to a gap or an overlap: edge `n` is `length`.
fn edge(length: u32, i: usize, n: usize) -> u32 {
    let n = n.max(1) as u64;
    ((u64::from(length) * i as u64 + n / 2) / n) as u32
}

/// `n` cards in `rows` rows as evenly as possible, fuller rows first: five in
/// three rows is 2, 2, 1.
fn spread(n: usize, rows: usize) -> Vec<usize> {
    let rows = rows.max(1);
    let (base, extra) = (n / rows, n % rows);
    (0..rows).map(|row| base + usize::from(row < extra)).collect()
}

/// How far a box's shape is from 16:9, the camera's: zero at 16:9, the same
/// either side for a box twice as wide or twice as tall.
fn off_video(width: f64, height: f64) -> f64 {
    ((width / height) / (16.0 / 9.0)).ln().abs()
}

/// How many cards go in each row, for `n` faces in a `width` x `height` box,
/// and how large the faces come out.
///
/// **The largest face wins**: of every column count, the one whose smallest
/// card has the largest shorter side, which is the largest square of face
/// shown uncropped (a camera is cropped to fill its card, and a face is in
/// the middle of the picture). A tie goes to the cards nearest the camera's
/// shape. Rows are filled evenly and a short row's cards widen to fill it, so
/// nothing is left empty.
fn arrangement(n: usize, width: u32, height: u32) -> (Vec<usize>, f64) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let mut best: Option<(Vec<usize>, f64, f64)> = None;
    for columns in 1..=n.max(1) {
        let rows = spread(n, n.div_ceil(columns));
        let tall = h / rows.len() as f64;
        let face = rows
            .iter()
            .map(|&k| (w / k.max(1) as f64).min(tall))
            .fold(f64::INFINITY, f64::min);
        let shape = off_video(w / rows[0].max(1) as f64, tall);
        let better = match &best {
            None => true,
            Some((_, score, off)) => face > score + 1e-9 || ((face - score).abs() <= 1e-9 && shape < off - 1e-9),
        };
        if better {
            best = Some((rows, face, shape));
        }
    }
    best.map_or((Vec::new(), 0.0), |(rows, face, _)| (rows, face))
}

/// `rows` of cards edge to edge inside `within`.
fn place(rows: &[usize], within: Rect) -> Vec<Rect> {
    let mut boxes = Vec::new();
    for (row, &count) in rows.iter().enumerate() {
        let top = within.y + edge(within.height, row, rows.len());
        let bottom = within.y + edge(within.height, row + 1, rows.len());
        for column in 0..count {
            let left = within.x + edge(within.width, column, count);
            let right = within.x + edge(within.width, column + 1, count);
            boxes.push(Rect { x: left, y: top, width: right - left, height: bottom - top });
        }
    }
    boxes
}

/// `n` faces packed edge to edge inside `within` ([`arrangement`]).
fn pack(n: usize, within: Rect) -> Vec<Rect> {
    if n == 0 {
        return Vec::new();
    }
    place(&arrangement(n, within.width, within.height).0, within)
}

/// The shares' boxes: split equally, as in share mode ([`share_grid`]), a
/// short last row widened to fill.
fn share_boxes(n: usize, within: Rect) -> Vec<Rect> {
    if n == 0 {
        return Vec::new();
    }
    let (columns, rows) = share_grid(n);
    let mut counts = vec![columns; rows.saturating_sub(1)];
    counts.push(n - columns * rows.saturating_sub(1));
    place(&counts, within)
}

/// The share strip's share of the side it is taken from, at least and at
/// most: thinner and the faces are stamps, thicker and the screen is.
const STRIP_MIN: f64 = 0.2;
const STRIP_MAX: f64 = 0.4;

/// `whole` split into the share's part and the faces' strip, the strip along
/// the right (`right`) or the bottom. The strip is what a 16:9 screen shown
/// whole would leave, within [`STRIP_MIN`] and [`STRIP_MAX`].
fn split(whole: Rect, right: bool) -> (Rect, Rect) {
    let (w, h) = (f64::from(whole.width), f64::from(whole.height));
    if right {
        let strip = (w - h * 16.0 / 9.0).clamp(w * STRIP_MIN, w * STRIP_MAX).round() as u32;
        let main = Rect { width: whole.width - strip, ..whole };
        (main, Rect { x: whole.x + main.width, width: strip, ..whole })
    } else {
        let strip = (h - w * 9.0 / 16.0).clamp(h * STRIP_MIN, h * STRIP_MAX).round() as u32;
        let main = Rect { height: whole.height - strip, ..whole };
        (main, Rect { y: whole.y + main.height, height: strip, ..whole })
    }
}

/// Compact view's boxes, for `shares` shared screens and `faces` cameras.
#[derive(Debug, PartialEq)]
pub(super) struct Compact {
    pub shares: Vec<Rect>,
    pub faces: Vec<Rect>,
}

/// Lays out compact view in `whole`.
///
/// Faces alone are packed edge to edge ([`arrangement`]). **With a share**,
/// the share takes the main part, shown whole, and the faces are packed into
/// a strip along whichever edge gives them the larger faces, the right on a
/// tie ([`split`]): a wide window puts them beside the screen, a tall one
/// under it. A share and no faces takes everything.
pub(super) fn compact(faces: usize, shares: usize, whole: Rect) -> Compact {
    if shares == 0 || faces == 0 {
        return Compact { shares: share_boxes(shares, whole), faces: pack(faces, whole) };
    }
    let beside = split(whole, true);
    let under = split(whole, false);
    let face = |strip: Rect| arrangement(faces, strip.width, strip.height).1;
    let (main, strip) = if face(beside.1) >= face(under.1) { beside } else { under };
    Compact { shares: share_boxes(shares, main), faces: pack(faces, strip) }
}

/// A card, for deciding what compact view shows.
#[derive(Clone, Copy, Debug)]
pub(super) struct Card {
    /// Its person is in my room.
    pub here: bool,
    /// It is ours: our camera or our share.
    pub ours: bool,
    /// A shared screen rather than a camera.
    pub screen: bool,
}

/// Which cards compact view shows, by index: the shares, then the faces,
/// each in card order.
///
/// Only my room. Our own share never (we can see our screen); our own camera
/// only with `show_self`. **Never nothing**: alone with our own camera
/// hidden, it is shown after all, rather than an empty window.
pub(super) fn compact_cards(cards: &[Card], show_self: bool) -> (Vec<usize>, Vec<usize>) {
    let shown = |card: &Card| card.here && !(card.ours && (card.screen || !show_self));
    let pick = |screen: bool| -> Vec<usize> {
        cards
            .iter()
            .enumerate()
            .filter(|(_, card)| card.screen == screen && shown(card))
            .map(|(index, _)| index)
            .collect()
    };
    let (shares, mut faces) = (pick(true), pick(false));
    if shares.is_empty() && faces.is_empty() {
        faces.extend(cards.iter().position(|card| card.ours && !card.screen));
    }
    (shares, faces)
}

/// Whether compact view is on, and whether starting a share turned it on.
///
/// **A share started switches to compact; stopping it switches back, unless
/// the person had a say in between.** A toggle by hand during the share
/// forgets the switch, so stopping changes nothing; so does a share that
/// starts while compact is already on. Local only, never saved: the page
/// resets it (to [`Default`], off) when the call ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CompactView {
    on: bool,
    /// Turned on by a share starting, and not touched since.
    switched: bool,
}

impl CompactView {
    pub(super) fn on(self) -> bool {
        self.on
    }

    /// The shortcut or a button: the person's choice, which stands.
    pub(super) fn toggle(&mut self) {
        self.on = !self.on;
        self.switched = false;
    }

    /// We started sharing; `auto` is the setting that switches.
    pub(super) fn share_started(&mut self, auto: bool) {
        if auto && !self.on {
            self.on = true;
            self.switched = true;
        }
    }

    /// We stopped sharing.
    pub(super) fn share_stopped(&mut self) {
        if self.switched {
            self.on = false;
            self.switched = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many cards land in each row at one width, given the breaks.
    fn row_lengths(tiles: usize, width: usize) -> Vec<usize> {
        let cols = columns(tiles);
        let mut rows = vec![0];
        for position in 1..=tiles {
            *rows.last_mut().unwrap() += 1;
            if break_after(cols, tiles, position, false).is_some() && position.is_multiple_of(cols[width]) {
                rows.push(0);
            }
        }
        rows
    }

    fn map(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        entries
            .iter()
            .map(|(id, room)| (id.to_string(), room.map(str::to_string)))
            .collect()
    }

    fn rooms_of(groups: &[Group]) -> Vec<Option<&str>> {
        groups.iter().map(|group| group.room.as_deref()).collect()
    }

    #[test]
    fn four_people_are_two_by_two_from_md_up() {
        assert_eq!(row_lengths(4, 1), vec![2, 2]);
        assert_eq!(row_lengths(4, 2), vec![2, 2]);
        assert_eq!(row_lengths(4, 0), vec![1, 1, 1, 1]);
    }

    #[test]
    fn a_short_last_row_is_just_shorter() {
        // Centred by `justify-center`, so nothing else is needed for it.
        assert_eq!(row_lengths(3, 1), vec![2, 1]);
        assert_eq!(row_lengths(5, 2), vec![3, 2]);
    }

    #[test]
    fn five_or_more_never_stack_into_one_column() {
        for tiles in 5..=12 {
            assert!(columns(tiles)[0] >= 2, "{tiles} tiles");
        }
    }

    #[test]
    fn breaks_show_exactly_where_a_row_ends() {
        // Three tiles: narrow breaks after 1 and 2, md after 2, xl never.
        let cols = columns(3);
        assert_eq!(break_after(cols, 3, 1, false), Some("basis-full h-0 md:hidden"));
        assert_eq!(break_after(cols, 3, 2, false), Some("basis-full h-0 xl:hidden"));
        // Never after the last card.
        assert_eq!(break_after(cols, 3, 3, false), None);
    }

    #[test]
    fn breaks_follow_the_global_columns_inside_a_group() {
        // Three tiles in all, two of them in a group: at xl the global three
        // columns mean no break inside the pair, at narrow one after the first.
        let cols = columns(3);
        assert_eq!(break_after(cols, 2, 1, false), Some("basis-full h-0 md:hidden"));
        assert_eq!(break_after(cols, 2, 2, false), None);
    }

    #[test]
    fn one_group_matches_the_old_table() {
        // Each card's height share, narrow / md / xl, copied from the per-count
        // class table this replaced, before it was deleted.
        let old: [(usize, [f64; 3]); 12] = [
            (1, [100.0, 100.0, 100.0]),
            (2, [50.0, 100.0, 100.0]),
            (3, [33.333, 50.0, 100.0]),
            (4, [25.0, 50.0, 50.0]),
            (5, [33.333, 33.333, 50.0]),
            (6, [33.333, 33.333, 50.0]),
            (7, [25.0, 33.333, 33.333]),
            (8, [25.0, 33.333, 33.333]),
            (9, [20.0, 33.333, 33.333]),
            (10, [25.0, 25.0, 25.0]),
            (11, [25.0, 25.0, 25.0]),
            (12, [25.0, 25.0, 25.0]),
        ];
        for (tiles, shares) in old {
            let ids: Vec<String> = (0..tiles).map(|i| format!("{i}")).collect();
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let groups = groups(&ids, &BTreeMap::new());
            assert_eq!(groups.len(), 1);
            let rows = rows(&groups, columns(tiles));
            for (width, share) in shares.into_iter().enumerate() {
                let derived = 100.0 / rows[width] as f64;
                assert!((derived - share).abs() < 0.01, "{tiles} tiles at width {width}: {derived} vs {share}");
            }
        }
    }

    #[test]
    fn main_comes_first_then_subrooms_in_room_order() {
        let rooms = map(&[
            ("a", Some("Room 10")),
            ("b", Some("Kitchen")),
            ("c", Some("Room 2")),
            ("d", None),
        ]);
        let groups = groups(&["a", "b", "c", "d"], &rooms);
        assert_eq!(rooms_of(&groups), [None, Some("Kitchen"), Some("Room 2"), Some("Room 10")]);
    }

    #[test]
    fn our_tile_is_in_our_group_not_first() {
        let rooms = map(&[("me", Some("Room 1")), ("p", None)]);
        let groups = groups(&["me", "p"], &rooms);
        assert_eq!(groups[0], Group { room: None, members: vec![1] });
        assert_eq!(groups[1], Group { room: Some("Room 1".into()), members: vec![0] });
    }

    #[test]
    fn arrival_order_is_kept_inside_a_group() {
        let rooms = map(&[("me", Some("Room 1")), ("x", Some("Room 1")), ("y", None), ("z", Some("Room 1"))]);
        let groups = groups(&["me", "z", "y", "x"], &rooms);
        assert_eq!(groups[1].members, [0, 1, 3]);
    }

    #[test]
    fn someone_not_yet_sampled_is_in_main() {
        let rooms = map(&[("a", Some("Room 1"))]);
        let groups = groups(&["a", "new"], &rooms);
        assert_eq!(groups[0], Group { room: None, members: vec![1] });
    }

    #[test]
    fn no_group_is_empty() {
        let rooms = map(&[("a", Some("Room 1")), ("b", Some("Room 1"))]);
        let groups = groups(&["a", "b"], &rooms);
        assert_eq!(rooms_of(&groups), [Some("Room 1")], "no main group when it has nobody");
        assert!(groups.iter().all(|group| !group.members.is_empty()));
    }

    #[test]
    fn a_group_boundary_adds_a_row() {
        // A and B in Room 1, C in main: at xl three columns, but two rows.
        let rooms = map(&[("a", Some("Room 1")), ("b", Some("Room 1")), ("c", None)]);
        let groups = groups(&["a", "b", "c"], &rooms);
        assert_eq!(rows(&groups, columns(3)), [3, 2, 2]);
    }

    #[test]
    fn the_label_height_is_the_one_the_tile_subtracts() {
        // `h-6` is 1.5rem, 24px at the root size.
        assert_eq!(LABEL_PX, 24);
        assert!(LABEL.contains("basis-full h-6 "));
        assert!(LABEL_MINE.contains("basis-full h-6 "));
        assert_eq!(TILE.matches(&format!("var(--labels)*{LABEL_PX}px")).count(), 3);
    }

    #[test]
    fn share_grids_split_equally() {
        let grids: Vec<_> = (1..=8).map(share_grid).collect();
        assert_eq!(grids, [(1, 1), (2, 1), (2, 2), (2, 2), (3, 2), (3, 2), (3, 3), (3, 3)]);
        for n in 1..=12 {
            let (cols, rows) = share_grid(n);
            assert!(cols * rows >= n, "{n} shares fit");
            assert!(cols * (rows - 1) < n, "{n} shares leave no empty row");
        }
    }

    #[test]
    fn share_sizing_never_divides_by_zero() {
        assert_eq!(share_sizing((0, 0), 0), "--share-cols:1;--share-rows:1;--strip-n:1");
        assert_eq!(share_sizing(share_grid(5), 4), "--share-cols:3;--share-rows:2;--strip-n:4");
    }

    #[test]
    fn here_is_the_shares_in_my_room() {
        let none: [Share; 0] = [];
        assert!(here(&none, None).is_empty());
        let shares = [
            Share { room: Some("Room 1") },
            Share { room: None },
            Share { room: Some("Room 1") },
        ];
        assert_eq!(here(&shares, Some("Room 1")), [0, 2], "ours, and one in our room");
        assert_eq!(here(&shares, None), [1], "only main's from main");
        assert!(here(&shares[1..2], Some("Room 2")).is_empty(), "one elsewhere is rows mode");
    }

    #[test]
    fn the_strip_puts_my_room_first_and_skips_its_shares() {
        // Cards: me (Room 1), my share, a (main), a's share, b (Room 1), c (Room 2).
        let rooms = map(&[("me", Some("Room 1")), ("b", Some("Room 1")), ("c", Some("Room 2"))]);
        let ids = ["me", "me", "a", "a", "b", "c"];
        let groups = groups(&ids, &rooms);
        // My share (1) is above; a's share (3) is in main, so in the strip.
        assert_eq!(strip(&groups, Some("Room 1"), &[1]), [0, 4, 2, 3, 5]);
        // From main with a's share above: main's cameras, then the rest.
        assert_eq!(strip(&groups, None, &[3]), [2, 0, 1, 4, 5]);
    }

    #[test]
    fn the_strip_height_is_the_one_the_share_cells_leave() {
        assert_eq!(STRIP_REM, 8);
        assert!(SHARE.contains(&format!("(100%-{STRIP_REM}rem)")));
        assert!(STRIP.contains(&format!("h-[calc({STRIP_REM}rem-12px)]")));
        // The strip card's margin is the 12px its height leaves out.
        assert!(STRIP.starts_with("relative my-1.5 "));
        assert!(SHARE.starts_with("relative my-1.5 "));
    }

    #[test]
    fn sizing_never_divides_by_zero() {
        assert_eq!(
            sizing([0, 2, 1], [1, 2, 0], 0),
            "--rows-n:1;--rows-md:2;--rows-xl:1;--cols-n:1;--cols-md:2;--cols-xl:1;--labels:0"
        );
    }

    /// `md:` and `xl:` moved up by the panel's width.
    fn moved(class: &str) -> String {
        class.replace("md:", &format!("min-[{}px]:", 768 + PANEL_PX)).replace("xl:", &format!("min-[{}px]:", 1280 + PANEL_PX))
    }

    #[test]
    fn the_panel_tile_is_the_tile_with_its_breakpoints_moved() {
        assert_eq!(TILE_PANEL, moved(TILE));
    }

    #[test]
    fn the_panel_breaks_are_the_breaks_with_their_breakpoints_moved() {
        for tiles in 1..=12 {
            let cols = columns(tiles);
            for position in 0..=tiles {
                assert_eq!(
                    break_after(cols, tiles, position, true).map(str::to_string),
                    break_after(cols, tiles, position, false).map(moved),
                    "{tiles} tiles, after {position}"
                );
            }
        }
    }

    #[test]
    fn the_container_leaves_the_panel_its_width() {
        assert_eq!(CONTAINER_PANEL, format!("{CONTAINER} pr-[{PANEL_PX}px]"));
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    fn area(width: u32, height: u32) -> Rect {
        rect(0, 0, width, height)
    }

    /// Cards in each row, top to bottom.
    fn rows_of(boxes: &[Rect]) -> Vec<usize> {
        let mut rows: Vec<(u32, usize)> = Vec::new();
        for b in boxes {
            match rows.last_mut() {
                Some((top, count)) if *top == b.y => *count += 1,
                _ => rows.push((b.y, 1)),
            }
        }
        rows.into_iter().map(|(_, count)| count).collect()
    }

    /// Every pixel of `within` is in exactly one box.
    fn tiles_exactly(boxes: &[Rect], within: Rect) {
        let covered: u64 = boxes.iter().map(|b| u64::from(b.width) * u64::from(b.height)).sum();
        assert_eq!(covered, u64::from(within.width) * u64::from(within.height), "{boxes:?}");
        for (i, a) in boxes.iter().enumerate() {
            assert!(a.x >= within.x && a.y >= within.y, "{a:?} starts outside {within:?}");
            assert!(a.x + a.width <= within.x + within.width && a.y + a.height <= within.y + within.height, "{a:?} leaves {within:?}");
            for b in &boxes[i + 1..] {
                let apart = a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y;
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn three_in_a_wide_short_window_are_one_row() {
        // 480x270: a column scores 90, two columns 135, a row of three 160.
        let laid = compact(3, 0, area(480, 270));
        assert_eq!(laid.faces, [rect(0, 0, 160, 270), rect(160, 0, 160, 270), rect(320, 0, 160, 270)]);
    }

    #[test]
    fn five_in_a_tall_narrow_window_are_two_columns() {
        // 300x700: a column scores 140, two columns 150 (rows 2, 2, 1).
        let laid = compact(5, 0, area(300, 700));
        assert_eq!(rows_of(&laid.faces), [2, 2, 1]);
        assert_eq!(laid.faces[0], rect(0, 0, 150, 233));
        assert_eq!(laid.faces[4], rect(0, 467, 300, 233), "the short row widens");
        tiles_exactly(&laid.faces, area(300, 700));
    }

    #[test]
    fn one_face_fills_the_area() {
        for (w, h) in [(480, 270), (300, 700), (1, 1)] {
            assert_eq!(compact(1, 0, area(w, h)).faces, [area(w, h)]);
        }
    }

    #[test]
    fn two_faces_sit_side_by_side_when_wide_and_stacked_when_tall() {
        assert_eq!(compact(2, 0, area(800, 300)).faces, [rect(0, 0, 400, 300), rect(400, 0, 400, 300)]);
        assert_eq!(compact(2, 0, area(300, 800)).faces, [rect(0, 0, 300, 400), rect(0, 400, 300, 400)]);
    }

    #[test]
    fn a_very_wide_window_is_one_row_and_a_very_tall_one_one_column() {
        assert_eq!(rows_of(&compact(4, 0, area(1600, 200)).faces), [4]);
        assert_eq!(rows_of(&compact(4, 0, area(200, 1600)).faces), [1, 1, 1, 1]);
    }

    #[test]
    fn a_tie_goes_to_the_shape_nearest_the_camera() {
        // 4 in a square: 2x2 (cards 200x200) or 4 in a row (100x400) or a
        // column (400x100); 2x2 has the largest face and wins outright.
        assert_eq!(rows_of(&compact(4, 0, area(400, 400)).faces), [2, 2]);
        // 2 in 200x200: side by side (100x200) and stacked (200x100) both
        // show a face 100 across; stacked is the nearer 16:9.
        assert_eq!(rows_of(&compact(2, 0, area(200, 200)).faces), [1, 1]);
    }

    #[test]
    fn edges_are_shared_and_nothing_is_left_over() {
        for n in 1..=13 {
            for (w, h) in [(480, 270), (300, 700), (1001, 333), (97, 1013), (1920, 1080), (7, 5)] {
                let laid = compact(n, 0, area(w, h));
                assert_eq!(laid.faces.len(), n);
                tiles_exactly(&laid.faces, area(w, h));
            }
        }
    }

    #[test]
    fn no_faces_lay_out_nothing() {
        assert_eq!(compact(0, 0, area(480, 270)), Compact { shares: vec![], faces: vec![] });
    }

    #[test]
    fn a_share_in_a_wide_window_puts_the_faces_beside_it() {
        // 480x270 is 16:9: the screen would leave nothing spare, so the strip
        // is its least, a fifth of the width; beside scores 96, under 54.
        let laid = compact(2, 1, area(480, 270));
        assert_eq!(laid.shares, [rect(0, 0, 384, 270)]);
        assert_eq!(laid.faces, [rect(384, 0, 96, 135), rect(384, 135, 96, 135)]);
    }

    #[test]
    fn a_share_in_a_tall_window_puts_the_faces_under_it() {
        // 400x600: a 16:9 screen leaves 375 below, capped at 40%, 240.
        let laid = compact(2, 1, area(400, 600));
        assert_eq!(laid.shares, [rect(0, 0, 400, 360)]);
        assert_eq!(laid.faces, [rect(0, 360, 200, 240), rect(200, 360, 200, 240)]);
    }

    #[test]
    fn a_share_and_faces_cover_the_area_between_them() {
        for (w, h) in [(480, 270), (400, 600), (1280, 400), (333, 999)] {
            for shares in 1..=4 {
                for faces in 0..=5 {
                    let laid = compact(faces, shares, area(w, h));
                    assert_eq!((laid.shares.len(), laid.faces.len()), (shares, faces));
                    let all: Vec<Rect> = laid.shares.iter().chain(&laid.faces).copied().collect();
                    tiles_exactly(&all, area(w, h));
                }
            }
        }
    }

    #[test]
    fn a_share_alone_takes_everything() {
        assert_eq!(compact(0, 1, area(480, 270)).shares, [area(480, 270)]);
    }

    #[test]
    fn an_unmeasured_area_is_a_sixteen_by_nine_stand_in_in_percent() {
        assert_eq!(bounds(None), STAND_IN);
        let zero = Some(Area { width: 0, height: 0, scale: 2.0 });
        assert_eq!(bounds(zero), STAND_IN, "a minimised window measures nothing");
        let broken = Some(Area { width: 800, height: 600, scale: 0.0 });
        assert_eq!(bounds(broken), STAND_IN);
        let laid = compact(2, 0, bounds(None));
        assert_eq!(compact_style(laid.faces[1], None), "left:50%;top:0%;width:50%;height:100%");
        assert!(laid.faces.iter().all(|b| b.width > 0 && b.height > 0));
    }

    #[test]
    fn a_measured_area_is_whole_css_pixels() {
        let retina = Some(Area { width: 961, height: 540, scale: 2.0 });
        assert_eq!(bounds(retina), area(480, 270));
        assert_eq!(compact_style(rect(160, 0, 160, 270), retina), "left:160px;top:0px;width:160px;height:270px");
        let odd = Some(Area { width: 1500, height: 900, scale: 1.5 });
        assert_eq!(bounds(odd), area(1000, 600));
    }

    #[test]
    fn compact_shows_only_my_room() {
        let card = |here, ours, screen| Card { here, ours, screen };
        // Me, my share, a (here), a's share, b (elsewhere), b's share.
        let cards = [
            card(true, true, false),
            card(true, true, true),
            card(true, false, false),
            card(true, false, true),
            card(false, false, false),
            card(false, false, true),
        ];
        assert_eq!(compact_cards(&cards, false), (vec![3], vec![2]));
        assert_eq!(compact_cards(&cards, true), (vec![3], vec![0, 2]), "our own camera when asked for");
    }

    #[test]
    fn compact_is_never_empty() {
        let alone = [Card { here: true, ours: true, screen: false }, Card { here: true, ours: true, screen: true }];
        assert_eq!(compact_cards(&alone, false), (vec![], vec![0]), "our own camera after all, never our share");
        // Everyone else in another room.
        let apart = [Card { here: true, ours: true, screen: false }, Card { here: false, ours: false, screen: false }];
        assert_eq!(compact_cards(&apart, false), (vec![], vec![0]));
    }

    #[test]
    fn starting_a_share_switches_and_stopping_switches_back() {
        let mut view = CompactView::default();
        view.share_started(true);
        assert!(view.on());
        view.share_stopped();
        assert!(!view.on());
    }

    #[test]
    fn with_the_setting_off_a_share_changes_nothing() {
        let mut view = CompactView::default();
        view.share_started(false);
        assert!(!view.on());
        view.share_stopped();
        assert!(!view.on());
    }

    #[test]
    fn a_toggle_during_a_share_stands_when_it_stops() {
        // Off by hand during the share: stays off.
        let mut view = CompactView::default();
        view.share_started(true);
        view.toggle();
        assert!(!view.on());
        view.share_stopped();
        assert!(!view.on());
        // Off and on again by hand: stays on.
        let mut view = CompactView::default();
        view.share_started(true);
        view.toggle();
        view.toggle();
        view.share_stopped();
        assert!(view.on(), "their choice, not the share's");
        // Switched by hand while the setting kept it off: stays on.
        let mut view = CompactView::default();
        view.share_started(false);
        view.toggle();
        view.share_stopped();
        assert!(view.on());
    }

    #[test]
    fn a_share_started_while_compact_leaves_it_compact() {
        let mut view = CompactView::default();
        view.toggle();
        view.share_started(true);
        view.share_stopped();
        assert!(view.on());
    }

    #[test]
    fn the_default_view_is_normal() {
        assert!(!CompactView::default().on());
    }
}
