//! Compact, tabular occupancy marker for limited voice channels.
use gpui::{Div, FontWeight, div, prelude::*, px};

fn labels(count: usize, limit: u64) -> (String, String) {
    (format!("{count:02}"), format!("{limit:02}"))
}

pub(super) fn pill(count: usize, limit: u64) -> Div {
    let (left, right) = labels(count, limit);
    let width = 10. + left.len().max(right.len()) as f32 * 7.;
    let half = |label: String, background: &str| {
        div()
            .flex()
            .items_center()
            .justify_center()
            .w(px(width))
            .h(px(16.))
            .bg(super::color(background))
            .child(label)
    };
    div()
        .flex_none()
        .flex()
        .rounded(px(9.))
        .overflow_hidden()
        .border_1()
        .border_color(super::color("--border-subtle"))
        .font_weight(FontWeight(600.))
        .font_features(super::voice_message::tnum())
        .text_size(px(11.))
        .line_height(px(14.))
        .text_color(super::color("--text-strong"))
        .child(half(left, "--background-surface-highest"))
        .child(half(right, "--background-base-lowest"))
}

#[test]
fn occupancy_preserves_overrides_and_pads_single_digits() {
    assert_eq!(labels(0, 2), ("00".into(), "02".into()));
    assert_eq!(labels(101, 99), ("101".into(), "99".into()));
}
