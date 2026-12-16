//! Colours that more than one kind of drawing must agree on.
//!
//! **The host colour lives in two places that cannot share a variable**: the
//! Tailwind input (`tailwind.css`, `--color-host`), which gives the tile
//! borders their literal classes (`border-host`, `border-host/40`), and the
//! constant here, for inline SVG and styles, which get no Tailwind rule. A
//! test reads the Tailwind input and fails if the two drift, so changing the
//! colour is one edit in each, caught if either is forgotten.
//!
//! Plain sRGB hex, not a palette shade: inline SVG on this renderer needs a
//! plain colour (Tailwind v4's palette is `oklch()`).

/// Someone who can host, or carries the call: sky blue, which nothing else
/// on a tile uses (emerald is talking and a good link, amber a stall or a
/// weak link, red a muted microphone or a poor link).
pub const HOST: &str = "#38bdf8";

/// The quiet strength (can host, carries nothing for us), as an alpha over
/// [`HOST`]: the `/40` in `border-host/40`.
#[allow(dead_code)] // for inline SVG and styles, which nothing draws in it yet
pub const HOST_QUIET_ALPHA: f32 = 0.4;

/// How healthy a node of the call looks, for the room map's badges and their
/// legend: the colours of the tiles' signal bars (`bg-emerald-400`,
/// `bg-amber-400`, `bg-red-500`, `border-neutral-500` in `signal.rs`), so
/// good, held and poor read the same everywhere. Separate constants because
/// the map is a widget painting numbers, which cannot take the palette's
/// `oklch()`: these are those four converted to sRGB through OKLab, and
/// emerald and amber lie slightly outside sRGB, so they are clipped to its
/// edge. Change a bar's class and its constant here together.
pub const GOOD: &str = "#00d492";
pub const HELD: &str = "#ffb900";
pub const POOR: &str = "#fb2c36";
pub const UNKNOWN: &str = "#737373";

/// A `#rrggbb` colour's three bytes, for painting it with something that
/// takes numbers rather than CSS (the room's map in the Topology tab).
pub fn rgb(hex: &str) -> Option<[u8; 3]> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.is_ascii() {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value Tailwind's `@theme` gives `name`, read from the input file.
    fn theme_colour(css: &str, name: &str) -> Option<String> {
        let at = css.find(&format!("{name}:"))?;
        let rest = &css[at + name.len() + 1..];
        Some(rest[..rest.find(';')?].trim().to_string())
    }

    #[test]
    fn the_tailwind_theme_and_the_svg_constant_agree_on_the_host_colour() {
        let css = include_str!("../../tailwind.css");
        assert!(css.contains("@theme"), "the host colour is a theme token");
        assert_eq!(theme_colour(css, "--color-host").as_deref(), Some(HOST));
    }

    #[test]
    fn the_host_colour_reads_as_bytes_and_nonsense_does_not() {
        assert_eq!(rgb(HOST), Some([0x38, 0xbd, 0xf8]));
        for bad in ["38bdf8", "#38bdf", "#38bdf8ff", "#zzzzzz", "#\u{e9}\u{e9}\u{e9}"] {
            assert_eq!(rgb(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_health_colours_are_the_signal_bars_classes_in_srgb() {
        // OKLab to linear sRGB to sRGB, as CSS Color 4 does it, clipped.
        fn srgb(l: f64, c: f64, h: f64) -> String {
            let (a, b) = (c * h.to_radians().cos(), c * h.to_radians().sin());
            let l_ = (l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
            let m_ = (l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
            let s_ = (l - 0.089_484_177_5 * a - 1.291_485_548 * b).powi(3);
            let linear = [
                4.076_741_662_1 * l_ - 3.307_711_591_3 * m_ + 0.230_969_929_2 * s_,
                -1.268_438_004_6 * l_ + 2.609_757_401_1 * m_ - 0.341_319_396_5 * s_,
                -0.004_196_086_3 * l_ - 0.703_418_614_7 * m_ + 1.707_614_701 * s_,
            ];
            let byte = |x: f64| {
                let x = x.clamp(0.0, 1.0);
                let y = if x <= 0.003_130_8 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
                (y * 255.0).round() as u8
            };
            format!("#{:02x}{:02x}{:02x}", byte(linear[0]), byte(linear[1]), byte(linear[2]))
        }
        // Tailwind v4's emerald-400, amber-400, red-500 and neutral-500.
        assert_eq!(srgb(0.765, 0.177, 163.223), GOOD);
        assert_eq!(srgb(0.828, 0.189, 84.429), HELD);
        assert_eq!(srgb(0.637, 0.237, 25.331), POOR);
        assert_eq!(srgb(0.556, 0.0, 0.0), UNKNOWN);
        for colour in [GOOD, HELD, POOR, UNKNOWN] {
            assert!(rgb(colour).is_some(), "{colour}");
        }
        // The bars still use those classes.
        let bars = include_str!("signal.rs");
        for class in ["bg-emerald-400", "bg-amber-400", "bg-red-500", "border-neutral-500"] {
            assert!(bars.contains(class), "{class}");
        }
    }

    #[test]
    fn quiet_is_the_alpha_the_tiles_used_before() {
        // `#38bdf866`: 0x66 of 0xff is exactly 0.4.
        assert_eq!((HOST_QUIET_ALPHA * 255.0).round() as u32, 0x66);
    }
}
