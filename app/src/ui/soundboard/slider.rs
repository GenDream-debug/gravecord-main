//! Bulletproof 28px interactive studio slider for the Soundboard mixer and editor.
//! Uses a zero-cost `canvas` overlay to record painted `Bounds<Pixels>` so
//! click-to-seek, continuous pointer drag (hosted in `Root`), and mouse-wheel
//! nudging work reliably across DPI scales and popout resizes without clipping.

use crate::soundboard::contract::SoundboardDragTarget;
use crate::ui::color;
use gpui::{
    AnyElement, Bounds, Context, FontWeight, IntoElement, MouseButton, Pixels, ScrollEvent,
    SharedString, Window, canvas, div, prelude::*, px, rgba,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Shared map recording the latest painted screen bounds for each active slider target.
pub type SliderBoundsMap = Rc<RefCell<HashMap<SoundboardDragTarget, Bounds<Pixels>>>>;

/// Visual and behavioral configuration for [`render_studio_slider`].
pub struct StudioSliderProps<'a> {
    pub id: &'static str,
    pub target: SoundboardDragTarget,
    pub label: &'a str,
    pub readout: String,
    pub ratio: f32,
    pub muted: bool,
    pub accent_rgb: u32,
    pub bounds_map: SliderBoundsMap,
}

/// Converts a window-space X coordinate into a clamped normalized ratio in `0.0..=1.0`.
pub(in crate::ui) fn ratio_from_bounds(x: Pixels, bounds: Bounds<Pixels>) -> f32 {
    let width = f32::from(bounds.size.width);
    let left = f32::from(bounds.origin.x);
    let pos = f32::from(x);
    if !width.is_finite() || width <= 0.0 || !left.is_finite() || !pos.is_finite() {
        return 0.0;
    }
    ((pos - left) / width).clamp(0.0, 1.0)
}

/// Shared generic map recording painted screen bounds for any slider target key.
pub type GenericSliderBoundsMap<T> = Rc<RefCell<HashMap<T, Bounds<Pixels>>>>;

/// Visual and behavioral configuration for [`render_generic_studio_slider`].
pub struct GenericStudioSliderProps<'a, T: Copy + Eq + std::hash::Hash + 'static> {
    pub id: SharedString,
    pub target: T,
    pub label: &'a str,
    pub readout: String,
    pub ratio: f32,
    pub muted: bool,
    pub accent_rgb: u32,
    pub bounds_map: GenericSliderBoundsMap<T>,
}

/// Renders a sleek `28 px` tall interactive studio slider for any target key type `T`.
pub(in crate::ui) fn render_generic_studio_slider<
    V: 'static,
    T: Copy + Eq + std::hash::Hash + 'static,
>(
    props: GenericStudioSliderProps<'_, T>,
    on_change: impl Fn(&mut V, f32, &mut Window, &mut Context<V>) + Clone + 'static,
    on_drag_start: impl Fn(&mut V, T, f32, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let GenericStudioSliderProps {
        id,
        target,
        label,
        readout,
        ratio,
        muted,
        accent_rgb,
        bounds_map,
    } = props;

    let clamped = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let display_ratio = if muted { 0.0 } else { clamped };
    let fill_rgba = rgba(((accent_rgb & 0x00FF_FFFF) << 8) | 0xFF);
    let has_header = !label.is_empty() || !readout.is_empty();

    let bounds_for_paint = bounds_map.clone();
    let bounds_for_down = bounds_map;

    let track = div()
        .id(id)
        .h(px(28.))
        .w_full()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .relative()
        .flex()
        .items_center()
        .cursor_pointer()
        .child(
            // Zero-cost bounds recorder so pointer drag & click resolve exact painted geometry.
            canvas(
                |_, _, _| {},
                move |bounds, _, _, _| {
                    bounds_for_paint.borrow_mut().insert(target, bounds);
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            // Visual 7px rounded rail + colored fill bar.
            div()
                .relative()
                .w_full()
                .h(px(7.))
                .rounded(px(4.))
                .bg(color("--background-mod-strong"))
                .border_1()
                .border_color(color("--border-subtle"))
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(display_ratio))
                        .rounded(px(4.))
                        .bg(if muted {
                            color("--text-muted")
                        } else {
                            fill_rgba
                        }),
                ),
        )
        .child(
            // 15px circular thumb inside a right-inset frame so 0% and 100% never clip.
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(0.))
                .right(px(15.))
                .flex()
                .items_center()
                .child(
                    div()
                        .absolute()
                        .left(gpui::relative(display_ratio))
                        .w(px(15.))
                        .h(px(15.))
                        .rounded_full()
                        .bg(gpui::white())
                        .border_2()
                        .border_color(if muted {
                            color("--text-muted")
                        } else {
                            fill_rgba
                        }),
                ),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let next_ratio = bounds_for_down
                    .borrow()
                    .get(&target)
                    .copied()
                    .map(|b| ratio_from_bounds(event.position.x, b))
                    .unwrap_or(clamped);
                on_drag_start(this, target, next_ratio, window, cx);
            }),
        )
        .on_click(|_, _, cx| {
            cx.stop_propagation();
        })
        .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, cx| {
            cx.stop_propagation();
            let dy = f32::from(event.delta.pixel_delta(px(16.)).y);
            if dy > 0.0 {
                let next = (clamped + 0.05).clamp(0.0, 1.0);
                on_change(this, next, window, cx);
            } else if dy < 0.0 {
                let next = (clamped - 0.05).clamp(0.0, 1.0);
                on_change(this, next, window, cx);
            }
        }));

    let mut wrapper = div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .flex_1()
        .min_w_0()
        .max_w_full()
        .overflow_hidden();

    if has_header {
        wrapper = wrapper.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .max_w_full()
                .overflow_hidden()
                .text_size(px(10.5))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if muted {
                            color("--text-muted")
                        } else {
                            color("--text-default")
                        })
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .ml(px(6.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if muted {
                            rgba(0xED42_45FF)
                        } else {
                            color("--text-muted")
                        })
                        .child(readout),
                ),
        );
    }

    wrapper.child(track).into_any_element()
}

/// Renders a sleek `28 px` tall interactive studio slider with a `7 px` rail,
/// colored fill bar, `15 px` circular thumb (inset so 0% and 100% never clip),
/// left-click drag start, and `±5%` scroll-wheel adjustment.
pub(in crate::ui) fn render_studio_slider<V: 'static>(
    props: StudioSliderProps<'_>,
    on_change: impl Fn(&mut V, f32, &mut Window, &mut Context<V>) + Clone + 'static,
    on_drag_start: impl Fn(&mut V, SoundboardDragTarget, f32, &mut Window, &mut Context<V>)
    + Clone
    + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    render_generic_studio_slider(
        GenericStudioSliderProps {
            id: SharedString::from(props.id),
            target: props.target,
            label: props.label,
            readout: props.readout,
            ratio: props.ratio,
            muted: props.muted,
            accent_rgb: props.accent_rgb,
            bounds_map: props.bounds_map,
        },
        on_change,
        on_drag_start,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::ratio_from_bounds;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn ratio_from_bounds_clamps_within_unit_interval() {
        let bounds = Bounds {
            origin: point(px(100.), px(20.)),
            size: size(px(200.), px(28.)),
        };
        assert_eq!(ratio_from_bounds(px(50.), bounds), 0.0);
        assert_eq!(ratio_from_bounds(px(100.), bounds), 0.0);
        assert!((ratio_from_bounds(px(150.), bounds) - 0.25).abs() < 1e-6);
        assert!((ratio_from_bounds(px(200.), bounds) - 0.5).abs() < 1e-6);
        assert_eq!(ratio_from_bounds(px(300.), bounds), 1.0);
        assert_eq!(ratio_from_bounds(px(450.), bounds), 1.0);
    }

    #[test]
    fn ratio_from_bounds_handles_invalid_dimensions() {
        let zero = Bounds {
            origin: point(px(10.), px(10.)),
            size: size(px(0.), px(28.)),
        };
        assert_eq!(ratio_from_bounds(px(50.), zero), 0.0);

        let neg = Bounds {
            origin: point(px(10.), px(10.)),
            size: size(px(-100.), px(28.)),
        };
        assert_eq!(ratio_from_bounds(px(50.), neg), 0.0);
    }
}
