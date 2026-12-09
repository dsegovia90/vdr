//! The tile area's size, for compact view's arrangement (`layout::compact`).
//!
//! **A widget is the only thing told a box's size.** Blitz has no resize
//! event for an element and no container queries, and the window's own size
//! is not the area's (the bar, the padding). But blitz paints every widget on
//! every window paint, a resize included, with its box's size in device
//! pixels and the scale (`blitz-paint`'s `process_custom_widget_node`; read in
//! the source). So an empty widget laid over the area hears every change of
//! its size, and passes it on only when it changed: any message wakes the
//! page, and a wake repaints the whole window.
//!
//! **It cannot feed back.** It is `absolute inset-0` in the area, so its own
//! size is the area's and never counts toward it; compact view's cards are
//! absolute too, so the arrangement this size chooses cannot change the area
//! either. The area's size comes from the page's column (`flex-1 min-h-0`)
//! alone. And `requires_redraw` is `false`: it never asks for a paint, only
//! listens to the ones that happen.

use anyrender::{RenderContext, Scene};
use blitz_dom::node::ComputedStyles;
use dioxus_native::prelude::*;
use dioxus_native::{CustomWidgetAttr, Widget};
use futures_channel::mpsc::UnboundedSender;

use super::layout::Area;
use crate::channel::use_channel;

/// Paints nothing; reports its size when it changes.
struct Measurer {
    tx: UnboundedSender<Area>,
    last: Option<Area>,
}

impl Widget for Measurer {
    /// Never: it has nothing to animate, and asking would repaint the window
    /// at the display's rate.
    fn requires_redraw(&self) -> bool {
        false
    }

    fn paint(&mut self, _ctx: &mut dyn RenderContext, _styles: &ComputedStyles, width: u32, height: u32, scale: f64) -> Scene {
        let now = Area { width, height, scale };
        if self.last != Some(now) {
            // Only queued here; the page reads it on its next turn, never
            // inside this paint.
            if self.tx.unbounded_send(now).is_ok() {
                self.last = Some(now);
            }
        }
        Scene::new()
    }
}

/// Lays an empty widget over its positioned parent and writes the parent's
/// size into `area` whenever it changes. A box of 0x0 is never painted, so a
/// hidden or minimised area leaves the last size in place.
#[component]
pub fn Measure(mut area: Signal<Option<Area>>) -> Element {
    let tx = use_channel(move |next: Area| {
        if *area.peek() != Some(next) {
            area.set(Some(next));
        }
    });
    let widget = use_hook(move || CustomWidgetAttr::new(Measurer { tx, last: None }));
    rsx! {
        object { class: "pointer-events-none absolute inset-0", "data": widget.clone() }
    }
}
