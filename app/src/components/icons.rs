//! Small line icons for the control bar, drawn inline as SVG.
//!
//! Inline rather than as image files so they take `currentColor`: a button
//! recolours its icon by setting its own text colour, the same way it
//! recolours a label. 24-unit grid, 2-unit strokes, drawn at 18px.
//!
//! **Give the button a plain colour, not a Tailwind palette shade.** Blitz
//! swaps `currentColor` for the computed colour and hands the SVG to usvg,
//! and Tailwind v4's palette is `oklch()`, which that path drops: a button
//! with `text-neutral-100` showed no icon at all, while `text-white` did.

use dioxus_native::prelude::*;

/// A microphone; struck through while muted.
#[component]
pub fn MicIcon(off: bool) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            rect { x: "9", y: "2", width: "6", height: "12", rx: "3" }
            path { d: "M5 10v1a7 7 0 0 0 14 0v-1" }
            path { d: "M12 18v4" }
            if off {
                path { d: "M3 3l18 18" }
            }
        }
    }
}

/// A video camera; struck through while off.
#[component]
pub fn CameraIcon(off: bool) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            rect { x: "2", y: "6", width: "14", height: "12", rx: "2" }
            path { d: "M16 10l6-3v10l-6-3" }
            if off {
                path { d: "M3 3l18 18" }
            }
        }
    }
}

/// A door with an arrow leaving it.
#[component]
pub fn LeaveIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4" }
            path { d: "M16 17l5-5-5-5" }
            path { d: "M21 12H9" }
        }
    }
}

/// A head and shoulders: someone whose camera is off, and the settings'
/// Profile tab at the rail's 16 px.
#[component]
pub fn PersonIcon(#[props(default = 32)] size: u32) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "{size}",
            height: "{size}",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.75",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "8", r: "4" }
            path { d: "M4 21a8 8 0 0 1 16 0" }
        }
    }
}

/// A speaker with sound coming out; struck through while muted.
#[component]
pub fn SpeakerIcon(off: bool) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M11 5L6 9H2v6h4l5 4V5z" }
            path { d: "M15.5 8.5a5 5 0 0 1 0 7" }
            path { d: "M19 5a10 10 0 0 1 0 14" }
            if off {
                path { d: "M3 3l18 18" }
            }
        }
    }
}

/// A monitor; its screen filled in while we are sharing it.
#[component]
pub fn ScreenIcon(on: bool) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            rect { x: "2", y: "3", width: "20", height: "14", rx: "2" }
            path { d: "M8 21h8" }
            path { d: "M12 17v4" }
            if on {
                rect { x: "5", y: "6", width: "14", height: "8", rx: "1", fill: "currentColor", stroke: "none" }
            }
        }
    }
}

/// A cog: the settings.
#[component]
pub fn GearIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "3" }
            path { d: "M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" }
        }
    }
}

/// A keyboard: the shortcuts tab.
#[component]
pub fn KeyboardIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            rect { x: "2", y: "5", width: "20", height: "14", rx: "2" }
            path { d: "M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 13h.01M18 13h.01M8 16h8" }
            path { d: "M10 13h4" }
        }
    }
}

/// An "i" in a circle: the about tab.
#[component]
pub fn InfoIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "10" }
            path { d: "M12 16v-4" }
            path { d: "M12 8h.01" }
        }
    }
}

/// A laboratory flask: the settings' Experimental tab.
#[component]
pub fn FlaskIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M9 3h6" }
            path { d: "M10 3v6l-5.5 9.5A2 2 0 0 0 6.2 21.5h11.6a2 2 0 0 0 1.7-3L14 9V3" }
            path { d: "M7.5 15h9" }
        }
    }
}

/// Three bars of a chart: the settings' Network tab.
#[component]
pub fn ChartIcon() -> Element {
    rsx! {
        svg {
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M6 20v-6" }
            path { d: "M12 20V4" }
            path { d: "M18 20V10" }
        }
    }
}

/// Three nodes joined by lines: the settings' Topology tab. Hollow circles,
/// so at 16 px it reads as things connected rather than a filled triangle.
#[component]
pub fn TopologyIcon() -> Element {
    rsx! {
        svg {
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "5", r: "2.5" }
            circle { cx: "5", cy: "19", r: "2.5" }
            circle { cx: "19", cy: "19", r: "2.5" }
            path { d: "M10.66 7.68L6.34 16.32" }
            path { d: "M13.34 7.68L17.66 16.32" }
            path { d: "M8 19h8" }
        }
    }
}

/// An arrow into a tray: the settings' Updates tab.
#[component]
pub fn UpdateIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" }
            path { d: "M7 10l5 5 5-5" }
            path { d: "M12 15V3" }
        }
    }
}

/// A cross: closes the settings window.
#[component]
pub fn CloseIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M18 6 6 18" }
            path { d: "M6 6l12 12" }
        }
    }
}

/// Compact view: two arrows drawing in to the middle to enter it (`on`
/// false), and pointing out to the corners to leave it (`on` true).
#[component]
pub fn CompactIcon(on: bool) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            if on {
                path { d: "M15 3h6v6" }
                path { d: "M9 21H3v-6" }
                path { d: "M21 3l-7 7" }
                path { d: "M3 21l7-7" }
            } else {
                path { d: "M4 14h6v6" }
                path { d: "M20 10h-6V4" }
                path { d: "M14 10l7-7" }
                path { d: "M3 21l7-7" }
            }
        }
    }
}

/// Lines of text in a speech bubble: the transcript.
#[component]
pub fn TranscriptIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "18",
            height: "18",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" }
            path { d: "M8 8h8" }
            path { d: "M8 12h5" }
        }
    }
}

/// A pushpin: filled while a recent room is pinned.
#[component]
pub fn PinIcon(on: bool) -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: if on { "currentColor" } else { "none" },
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M9 3h6l-1 6 4 4H6l4-4z" }
            path { d: "M12 13v8" }
        }
    }
}

/// A small downward triangle: opens a menu.
///
/// **Drawn, not the ▾ character.** A glyph depends on the system's fonts, and
/// on Linux the text engine looks for a fallback font by script, not by
/// character (read in fontique's fontconfig backend, not seen on a screen), so
/// a sans font without U+25BE can leave the arrow blank there.
#[component]
pub fn CaretIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "10",
            height: "10",
            view_box: "0 0 24 24",
            fill: "currentColor",
            stroke: "none",
            path { d: "M4 8h16l-8 10z" }
        }
    }
}

/// Lines of text: on a tile, that this person transcribes the call. Smaller
/// than the bar's icons, to sit in the name label.
#[component]
pub fn TranscribingIcon() -> Element {
    rsx! {
        svg {
            // Needed: blitz hands the serialized subtree to usvg, which only
            // accepts a root in the SVG namespace.
            xmlns: "http://www.w3.org/2000/svg",
            width: "14",
            height: "14",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2.5",
            stroke_linecap: "round",
            path { d: "M4 6h16" }
            path { d: "M4 12h16" }
            path { d: "M4 18h10" }
        }
    }
}
