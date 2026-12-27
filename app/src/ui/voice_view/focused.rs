//! Guild focus uses the existing tile, voice controls and source keys.
use super::*;
use crate::ui::{member_avatars::Size, motion};

pub(super) fn surface(card: bool) -> Rgba {
    if crate::ui::theme() != Theme::Dark {
        color(if card {
            "--background-surface-high"
        } else {
            "--background-base-lower"
        })
    } else {
        gpui::rgb(if card { 0x1b1d22 } else { 0x101218 })
    }
}

const HEADER: f32 = 50.;
const DOCK: f32 = 78.;
const STRIP: f32 = 68.;

pub(super) fn compact_chooser(width: f32, height: f32) -> bool {
    width < 500. || height < 460.
}

// Keep live frames fully opaque. Only fade in the identity and the switcher.
fn appear(key: u64) -> f32 {
    if motion::reduced() || !motion::window_active() {
        return 1.;
    }
    motion::enter_between(
        key,
        0.78,
        1.,
        motion::Drive::Css(motion::css(150., motion::Ease::EaseOut).full_motion()),
    )
}

pub(super) fn inline_identity(width: f32, height: f32) -> bool {
    width >= 176. && height < 144.
}

#[derive(Debug)]
struct Layout {
    top: f32,
    width: f32,
    height: f32,
    strip_top: Option<f32>,
}

fn layout(
    w: f32,
    h: f32,
    aspect: Option<f32>,
    preview: bool,
    hidden: bool,
    fullscreen: bool,
    stream_focus: bool,
) -> Layout {
    let (top, bottom) = if fullscreen { (0., 0.) } else { (HEADER, DOCK) };
    // During screen-share focus, never reserve space for the redundant bottom thumbnail strip.
    let strip = !stream_focus && !hidden && !fullscreen;
    let available = (h - top - bottom - if strip { STRIP } else { 0. }).max(1.);
    let (width, height) = if let Some(ratio) = aspect {
        let span = if fullscreen || stream_focus {
            if preview && !fullscreen {
                (w - 24.).min(1180.)
            } else {
                w
            }
        } else if preview {
            (w - 24.).min(1180.)
        } else {
            w - 16.
        };
        let width = span.max(1.).min(available * ratio);
        (width, width / ratio)
    } else {
        (
            (w - 24.).clamp(1., 1200.),
            if w < 348. || h < 425. {
                available.min(96.)
            } else {
                available.min((h * 0.36).clamp(246., 320.))
            },
        )
    };
    let top = top + (available - height) * 0.5;
    Layout {
        top,
        width,
        height,
        strip_top: strip.then_some(top + height + 6.),
    }
}

pub(super) fn hero(width: f32, height: f32) -> CallProfileCardLayout {
    let mut card = call_profile_card_layout(width, height);
    if inline_identity(width, height) {
        card.avatar_size = Size::CallTile;
        card.avatar_px = 48.;
        card.banner_h = height;
        card.avatar_top = ((height - 48.) / 2.).max(0.);
        card.pill_height = 24.;
        card.pill_font = 15.;
    } else if height >= 216. && width >= 200. {
        card.avatar_size = Size::ModalCompact;
        card.avatar_px = 96.;
        card.banner_h = (height - 94.).clamp(120., 220.);
        card.avatar_top = card.banner_h - 48.;
        card.ring_spread = 4.;
        card.pill_height = 30.;
    }
    card
}

pub(super) fn label_top(card: CallProfileCardLayout, height: f32) -> f32 {
    (card.avatar_top + card.avatar_px + card.avatar_px * 0.13 + 3.)
        .min((height - card.pill_height - 2.).max(0.))
}

pub(super) fn tile_key(user: Id, kind: TileKind) -> String {
    format!("call-grid-{user}-{kind:?}")
}

#[derive(Default)]
pub(super) struct Strip {
    pub(super) chooser_open: bool,
    revealed: std::cell::Cell<Option<(Id, usize, usize, u32)>>,
}

impl Root {
    pub(in crate::ui) fn back_to_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, kind)) = self.vv.focus.tile {
            self.vv.focus.grid();
            self.vv.switcher.chooser_open = false;
            if self.video.ended_focus.is_some() {
                self.video.ended_focus = None;
                self.video.ended_failed = false;
                self.video.ended_retryable = false;
            }
            window.focus(&self.stop(&tile_key(id, kind), cx), cx);
            self.vv.switcher.revealed.set(None);
            self.vv.strip_state.reset_reveal();
            self.voice_view_moved(cx);
            cx.notify();
        }
    }

    pub(super) fn guild_focus_body(
        &mut self,
        people: &[Participant],
        index: usize,
        width: f32,
        height: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let person = &people[index];
        let is_stream_focus = person.tile.kind == TileKind::Stream;
        let media = is_live_call_tile(person);
        let preview = is_stream_focus && self.stream_watch_progress(person.tile.user).is_none();
        let compact = compact_chooser(width, height) && !self.vv.fullscreen && !is_stream_focus;
        let hidden = if is_stream_focus {
            true
        } else if compact {
            !self.vv.switcher.chooser_open
        } else {
            self.vv.members_hidden
        };
        let geometry = layout(
            width,
            height,
            media.then(|| self.focus_aspect(person)),
            preview,
            hidden,
            self.vv.fullscreen,
            is_stream_focus,
        );
        self.vv.controls_bottom.set(if self.vv.fullscreen {
            (72. - (height - geometry.height) * 0.5).max(0.)
        } else {
            0.
        });
        if is_stream_focus {
            self.vv.switcher.chooser_open = false;
            let big = GridLayout {
                columns: 1,
                rows: 1,
                tile_width: geometry.width,
                tile_height: geometry.height,
                pad_top: 0.,
                pad_bottom: 0.,
            };
            // Keep legitimate companion cameras docked in the outer viewport coordinates
            // (so drag/resize origins match call_origin() without a 50px inset offset or
            // double-counted bottom clearance) and never render a redundant thumbnail strip.
            let cameras = if !preview && !self.vv.outside && width >= 200. && height >= 200. {
                let others: Vec<&Participant> = people
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| *at != index)
                    .map(|(_, p)| p)
                    .collect();
                let me = self.stores.current_user.as_ref().map(|user| user.id);
                let order = crate::ui::call_cameras::companions(
                    &person.tile,
                    others.iter().map(|p| (&p.tile, p.hidden || p.ended)),
                    me,
                );
                let count = order.iter().flatten().count();
                (count != 0).then(|| {
                    let cam_layout = self.call_camera_layout(count, (width, height));
                    let clearance = cam_layout.zoom_clearance((geometry.width, geometry.height));
                    self.vv
                        .controls_bottom
                        .set(self.vv.controls_bottom.get().max(clearance));
                    let small = GridLayout {
                        tile_width: cam_layout.tile.0,
                        tile_height: cam_layout.tile.1,
                        ..big
                    };
                    let tiles = order
                        .into_iter()
                        .flatten()
                        .map(|i| self.tile(others[i], small, true, false, cx))
                        .collect();
                    self.call_cameras_layer(tiles, cam_layout, cx)
                })
            } else {
                None
            };
            if cameras.is_none() && !self.vv.outside {
                self.call_cameras.cancel();
            }
            return div()
                .absolute()
                .inset_0()
                .bg(surface(false))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(geometry.top))
                        .h(px(geometry.height))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child({
                            let no_border =
                                geometry.width >= width - 0.5 || geometry.height >= height - 0.5;
                            self.tile(person, big, false, no_border, cx)
                        }),
                )
                .children(cameras)
                .into_any_element();
        }
        if media && ((!compact && self.vv.members_hidden) || self.vv.fullscreen) && !preview {
            // Keep the existing draggable companion cameras and zoom clearance for camera-only focus.
            let inset = if self.vv.fullscreen { 0. } else { HEADER };
            let inner = (height - inset - if self.vv.fullscreen { 0. } else { DOCK }).max(1.);
            return div()
                .absolute()
                .inset_0()
                .bg(surface(false))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(inset))
                        .h(px(inner))
                        .child(self.focus_body(people, index, width, inner, cx)),
                )
                .into_any_element();
        }
        self.call_cameras.cancel();
        let user_count = {
            let mut ids: Vec<Id> = people.iter().map(|p| p.tile.user).collect();
            ids.sort_unstable();
            ids.dedup();
            ids.len()
        };
        let can_invite = !self.vv.outside
            && self.current_channel().is_some_and(|ch| {
                self.can_in_channel(ch, dc_state::permissions::CREATE_INSTANT_INVITE)
            });
        if !media {
            let top = if self.vv.fullscreen { 0. } else { HEADER };
            let bottom = if self.vv.fullscreen { 0. } else { DOCK };
            let show_strip = !hidden && !self.vv.fullscreen;
            let strip_h = if show_strip { STRIP } else { 0. };
            let showcase_h = (height - top - bottom - strip_h).max(1.);
            let guild = (self.vv.shown_call.0 != 0).then_some(self.vv.shown_call.0);
            self.ensure_focused_profile_fetched(person.tile.user, guild);
            let data = self.focused_participant_data(person, guild, self.vv.shown_call.1, None);
            let showcase =
                self.render_participant_showcase(person, &data, width, showcase_h, window, cx);
            return div()
                .absolute()
                .inset_0()
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(data.ambient.top, 0.),
                    linear_color_stop(data.ambient.bottom, 1.),
                ))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(top))
                        .h(px(showcase_h))
                        .opacity(appear(motion::key(&("call-identity", person.tile.user))))
                        .child(showcase),
                )
                .when(show_strip, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top(px(top + showcase_h + 2.))
                            .h(px(STRIP))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(appear(motion::key(&("call-strip", self.vv.shown_call))))
                            .child(
                                self.render_unified_strip(
                                    people, user_count, width, can_invite, cx,
                                ),
                            ),
                    )
                })
                .into_any_element();
        }
        let big = GridLayout {
            columns: 1,
            rows: 1,
            tile_width: geometry.width,
            tile_height: geometry.height,
            pad_top: 0.,
            pad_bottom: 0.,
        };
        div()
            .absolute()
            .inset_0()
            .bg(surface(false))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(geometry.top))
                    .h(px(geometry.height))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child({
                        let no_border =
                            geometry.width >= width - 0.5 || geometry.height >= height - 0.5;
                        self.tile(person, big, false, no_border, cx)
                    }),
            )
            .when_some(geometry.strip_top, |d, y| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(y))
                        .flex()
                        .justify_center()
                        .opacity(appear(motion::key(&("call-strip", self.vv.shown_call))))
                        .child(
                            self.render_unified_strip(people, user_count, width, can_invite, cx),
                        ),
                )
            })
            .into_any_element()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Escape {
    Pass,
    Fullscreen,
    Grid,
}

fn escape_layer(busy: bool, fullscreen: bool, focused: bool) -> Escape {
    if busy {
        Escape::Pass
    } else if fullscreen {
        Escape::Fullscreen
    } else if focused {
        Escape::Grid
    } else {
        Escape::Pass
    }
}

impl Root {
    pub(in crate::ui) fn call_escape(
        &mut self,
        busy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let focused_tile = self.vv.focus.tile;
        let focused = (self.voice_view_open() || self.dm_call_shown())
            && !self.call_popped_out()
            && focused_tile.is_some()
            && self
                .call
                .as_ref()
                .is_some_and(|call| Some(call.channel) == self.channel);
        let chooser_visible = focused_tile.is_some_and(|(_, kind)| kind != TileKind::Stream);
        if !busy
            && focused
            && chooser_visible
            && !self.vv.fullscreen
            && self.vv.switcher.chooser_open
        {
            self.vv.switcher.chooser_open = false;
            window.focus(&self.stop("tool-focus-members", cx), cx);
            cx.notify();
            return true;
        }
        match escape_layer(busy, self.vv.fullscreen, focused) {
            Escape::Pass => return false,
            Escape::Fullscreen => self.toggle_call_fullscreen(window, cx),
            Escape::Grid => self.back_to_grid(window, cx),
        }
        true
    }
}

// Keep the player and its controls outside the chat's hit mask. Below the
// minimum side-by-side width the chat remains a dismissible overlay.
pub(super) fn guild_chat(width: f32, open: bool) -> (f32, f32) {
    if open && width >= 520. {
        let panel = (width - 300.).min(CHAT_WIDTH);
        (panel, panel)
    } else {
        voice_chat_layout(width, open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn voice_regression_bounds_and_aspect_with_dpi_and_chat() {
        for (w, h) in [
            (1280., 720.),
            (1366., 768.),
            (1920., 1080.),
            (2560., 1440.),
            (1000., 600.),
        ] {
            for dpi in [1., 1.25, 1.5] {
                for chat in [true, false] {
                    let outer = w / dpi - 375.;
                    let width = outer - guild_chat(outer, chat).0;
                    let height = h / dpi - 32.;
                    for aspect in [None, Some(9. / 16.), Some(16. / 9.), Some(32. / 9.)] {
                        for hidden in [true, false] {
                            for fullscreen in [true, false] {
                                let area =
                                    layout(width, height, aspect, false, hidden, fullscreen, false);
                                assert!(
                                    area.width > 0.
                                        && area.width <= width + 0.01
                                        && area.height > 0.
                                );
                                if let Some(ratio) = aspect {
                                    assert!((area.width / area.height - ratio).abs() < 0.001);
                                } else {
                                    let card = hero(area.width, area.height);
                                    if inline_identity(area.width, area.height) {
                                        assert!(card.avatar_top >= 6.);
                                        assert!(
                                            card.avatar_top + card.avatar_px + 6. <= area.height
                                        );
                                    } else {
                                        assert!(
                                            card.avatar_top + card.avatar_px
                                                <= label_top(card, area.height)
                                        );
                                    }
                                }
                                if !fullscreen {
                                    assert!(area.top >= HEADER - 0.01);
                                    let end = area.top + area.height;
                                    assert!(end <= height - DOCK + 0.01);
                                    if let Some(y) = area.strip_top {
                                        assert!(y >= end && y + 62. <= height - DOCK + 0.01);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn voice_regression_compact_chooser_reclaims_space() {
        for (w, h) in [(300., 548.), (565., 414.), (356., 352.)] {
            assert!(compact_chooser(w, h));
            let closed = layout(w, h, Some(9. / 16.), false, true, false, false);
            let open = layout(w, h, Some(9. / 16.), false, false, false, false);
            assert!(closed.strip_top.is_none() && closed.height > open.height);
            assert!(open.strip_top.unwrap() + 62. <= h - DOCK + 0.01);
            let voice = layout(w, h, None, false, false, false, false);
            assert!(inline_identity(voice.width, voice.height));
        }
        assert!(!compact_chooser(904., 688.));
    }

    #[test]
    fn stream_focus_never_reserves_strip_and_maximizes_frame() {
        for (w, h) in [(900., 600.), (1280., 885.), (1920., 1080.)] {
            let stream = layout(w, h, Some(16. / 9.), false, false, false, true);
            assert!(stream.strip_top.is_none(), "no strip during stream focus");
            let with_strip = layout(w, h, Some(16. / 9.), false, false, false, false);
            assert!(
                stream.width >= with_strip.width && stream.height >= with_strip.height,
                "stream focus reclaims space at {w}x{h}"
            );
            assert!(stream.top >= HEADER - 0.01);
            assert!(stream.top + stream.height <= h - DOCK + 0.01);
            assert!((stream.width / stream.height - 16. / 9.).abs() < 0.001);
            // Camera focus with strip visible keeps its strip.
            assert!(with_strip.strip_top.is_some());
        }
    }

    #[test]
    fn voice_regression_one_escape_per_layer() {
        assert_eq!(escape_layer(true, true, true), Escape::Pass);
        assert_eq!(escape_layer(false, true, true), Escape::Fullscreen);
        assert_eq!(escape_layer(false, false, true), Escape::Grid);
        assert_eq!(escape_layer(false, false, false), Escape::Pass);
    }

    #[test]
    fn voice_regression_dual_source_camera_fallback_and_departure() {
        use TileKind::*;
        let mut focus = video_tiles::Focus::default();
        let mut camera = Candidate {
            user: 9,
            kind: User,
            name: "peer".to_owned(),
            video: true,
            going_live: true,
            local_video_disabled: false,
            connected: false,
        };
        let share = Candidate {
            kind: Stream,
            ..camera.clone()
        };
        focus.click(9, User);
        assert!(video_tiles::shows_video(&camera));
        focus.click(9, Stream);
        assert_eq!(focus.tile, Some((9, Stream)));
        focus.click(9, User);
        camera.video = false;
        assert!(!video_tiles::shows_video(&camera));
        for candidates in [
            vec![share.clone(), camera.clone()],
            vec![camera.clone(), share],
        ] {
            focus.keep_if(|id, kind| candidates.iter().any(|c| (c.user, c.kind) == (id, kind)));
            assert_eq!(focus.tile, Some((9, User)));
        }
        focus.click(9, User);
        assert_eq!(focus.tile, None);
        focus.click(9, Stream);
        focus.keep_if(|id, kind| (camera.user, camera.kind) == (id, kind));
        assert_eq!(focus.tile, None);
    }

    #[test]
    fn voice_regression_stream_transitions_and_end() {
        use StreamTilePhase::*;
        for (progress, picture, ended, failed, expected) in [
            (None, false, false, false, Preview),
            (Some(false), false, false, false, Connecting),
            (Some(true), false, false, false, Loading),
            (Some(true), true, false, false, Picture),
            (Some(false), false, false, false, Connecting),
            (Some(true), true, true, true, Failed),
            (None, true, true, false, Ended),
            (None, true, false, false, Preview),
        ] {
            assert_eq!(stream_phase(progress, picture, ended, failed), expected);
        }
    }
}
