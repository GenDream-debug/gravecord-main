//! Shared call chrome: responsive Invite/Activity card & strip tile, unified smart participant
//! strip (CompactActionBar when alone, scrollable ParticipantDock for 2+ users), crisp header chat
//! button, and tile / floating-dock visual helpers.

use super::contract::{StripMode, strip_mode_for};
use super::*;
use crate::ui::{keyboard, member_avatars::Size};

const INVITE_ART_MAX_W: f32 = 311.66;
const INVITE_ART_MAX_H: f32 = 163.62;
const INVITE_ART_ASPECT: f32 = INVITE_ART_MAX_W / INVITE_ART_MAX_H;
const STRIP_GAP: f32 = 10.;
const STRIP_INVITE_SLOT_W: f32 = 46.;

/// Scroll and auto-reveal state for `Root::render_unified_strip`.
#[derive(Default)]
pub(super) struct StripState {
    pub(super) scroll: gpui::ScrollHandle,
    pub(super) revealed: std::cell::Cell<Option<(Id, usize, usize, u32)>>,
}

impl StripState {
    pub(super) fn reset_reveal(&self) {
        self.revealed.set(None);
    }
}

/// Deterministic layout decisions for the grid Invite/Activity card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct InviteCardLayout {
    pub(super) stacked: bool,
    pub(super) show_art: bool,
    pub(super) art_w: f32,
    pub(super) art_h: f32,
    pub(super) compact: bool,
}

/// Computes responsive artwork scaling and button stacking so labels like Italian
/// `"Invita nella chat vocale"` and `"Scegli attività"` never clip or get crushed by the art.
pub(super) fn compute_invite_card_layout(tile_w: f32, tile_h: f32) -> InviteCardLayout {
    let w = tile_w.max(0.);
    let h = tile_h.max(0.);
    let stacked = w < 430.;
    let compact = w < 300. || h < 220.;
    if h < 185. || w < 210. {
        return InviteCardLayout {
            stacked,
            show_art: false,
            art_w: 0.,
            art_h: 0.,
            compact,
        };
    }
    let pad = if compact { 12. } else { 16. };
    let btn_h = if compact { 34. } else { 40. };
    let buttons_h = if stacked { btn_h * 2. + 8. } else { btn_h };
    let gap = if compact { 10. } else { 16. };
    let avail_w = (w - pad * 2.).max(0.);
    let avail_h = (h - pad * 2. - buttons_h - gap).max(0.);
    let art_w = avail_w
        .min(INVITE_ART_MAX_W)
        .min(avail_h * INVITE_ART_ASPECT);
    let art_h = art_w / INVITE_ART_ASPECT;
    if art_w < 80. || art_h < 42. {
        return InviteCardLayout {
            stacked,
            show_art: false,
            art_w: 0.,
            art_h: 0.,
            compact,
        };
    }
    InviteCardLayout {
        stacked,
        show_art: true,
        art_w,
        art_h,
        compact,
    }
}

/// Returns `true` when the `split.mixed` bottom strip tile is squeezed and should render compact
/// icon+short-label pills side by side instead of stacked full-label pills.
pub(super) fn compute_compact_strip_invite_layout(tile_w: f32, tile_h: f32) -> bool {
    tile_w < 190. || tile_h < 104.
}

/// Border color priority for call tiles and strip chips:
/// `streaming > soundboard > speaking > hovered > default`.
pub(super) fn tile_border_color(
    speaking: bool,
    soundboard: bool,
    streaming: bool,
    hovered: bool,
) -> Rgba {
    if streaming {
        rgba(0xf23f42cc)
    } else if soundboard {
        rgba(0x5865f2e6)
    } else if speaking {
        rgba(0x23a55ae6)
    } else if hovered {
        rgba(0xffffff33)
    } else {
        rgba(0xffffff14)
    }
}

fn with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba {
        a: alpha.clamp(0., 1.),
        ..c
    }
}

/// Smooth two-layer gradient scrim over participant banners so banner artwork fades cleanly into
/// the tile base without a harsh horizontal seam.
pub(super) fn tile_banner_scrim(base: Rgba, inline: bool, guild_tile: bool) -> AnyElement {
    let top = if inline {
        rgba(0x00000099)
    } else {
        rgba(0x00000014)
    };
    let bottom = if guild_tile { base } else { rgba(0x00000094) };
    let mid_stop = if guild_tile {
        with_alpha(base, 0.45)
    } else {
        rgba(0x00000038)
    };
    div()
        .absolute()
        .inset_0()
        .child(div().absolute().inset_0().bg(linear_gradient(
            180.,
            linear_color_stop(top, 0.),
            linear_color_stop(mid_stop, 1.),
        )))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(gpui::relative(0.55))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(rgba(0x00000000), 0.),
                    linear_color_stop(bottom, 1.),
                )),
        )
        .into_any_element()
}

/// Elevated translucent shell for floating call control docks (`call_bar` / action pills).
pub(super) fn floating_dock_shell(inner: AnyElement) -> AnyElement {
    div()
        .px(px(10.))
        .py(px(6.))
        .rounded(px(16.))
        .border_1()
        .border_color(rgba(0xffffff20))
        .bg(rgba(0x13151ce8))
        .shadow(vec![gpui::BoxShadow {
            color: gpui::hsla(0., 0., 0., 0.42),
            offset: point(px(0.), px(10.)),
            blur_radius: px(28.),
            spread_radius: px(0.),
            inset: false,
        }])
        .flex()
        .items_center()
        .child(inner)
        .into_any_element()
}

fn strip_source_key(user: Id, kind: TileKind) -> String {
    format!("call-source-{user}-{kind:?}")
}

fn action_pill_shadow() -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::hsla(0., 0., 0., 0.28),
        offset: point(px(0.), px(6.)),
        blur_radius: px(18.),
        spread_radius: px(0.),
        inset: false,
    }]
}

impl Root {
    /// Responsive Invite/Activity card matching adjacent participant tile styling (`14px` radius in
    /// guild grid, `8px` otherwise, `1px` crisp rim, subtle elevation, `min_w_0` + `truncate`).
    pub(super) fn render_grid_invite_card(
        &self,
        layout: GridLayout,
        guild_grid: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let art = self.images.get(ART_URL).cloned();
        let spec = compute_invite_card_layout(layout.tile_width, layout.tile_height);
        let radius = if guild_grid { 14. } else { 8. };
        let pad = if spec.compact { 12. } else { 16. };
        let btn_h = if spec.compact { 34. } else { 40. };
        let font_sz = if spec.compact { 13.5 } else { 15. };
        let icon_sz = if spec.compact { 17. } else { 19. };
        let card_bg = if guild_grid {
            focused::surface(true)
        } else {
            mid("--background-base-lower")
        };

        let make_button = |id: &'static str, glyph: &'static str, label: &'static str| {
            div()
                .id(id)
                .min_w(px(0.))
                .when(spec.stacked, |d| d.w_full())
                .when(!spec.stacked, |d| d.max_w(px(260.)))
                .h(px(btn_h))
                .px(px(if spec.compact { 10. } else { 14. }))
                .rounded(px(8.))
                .border_1()
                .border_color(mid("--control-secondary-border-default"))
                .bg(mid("--control-secondary-background-default"))
                .hover(|s| s.bg(rgba(0xffffff22)).border_color(rgba(0xffffff30)))
                .active(|s| s.bg(rgba(0xffffff16)))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(px(font_sz))
                .line_height(px(font_sz + 4.))
                .font_weight(FontWeight(500.))
                .text_color(mid("--control-secondary-text-default"))
                .child(div().flex_none().flex().items_center().child(icon(
                    glyph,
                    icon_sz,
                    "--control-secondary-text-default",
                )))
                .child(div().min_w(px(0.)).truncate().child(label))
        };

        let invite_btn = make_button(
            "vcard-invite",
            "voice_view_invite_button",
            dc_intl::tr("Invite to Voice"),
        )
        .on_click(cx.listener(|this, _, _, cx| this.open_invite(cx)));

        let activity_btn = make_button(
            "vcard-activity",
            "voice_view_activity",
            dc_intl::tr("Choose Activity"),
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.voice_activity_clicked(window, cx);
        }));

        let buttons = if spec.stacked {
            div()
                .w_full()
                .max_w(px(280.))
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(invite_btn)
                .child(activity_btn)
        } else {
            div()
                .w_full()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(invite_btn)
                .child(activity_btn)
        };

        div()
            .flex_none()
            .relative()
            .w(px(layout.tile_width))
            .h(px(layout.tile_height))
            .rounded(px(radius))
            .border_1()
            .border_color(rgba(0xffffff1a))
            .overflow_hidden()
            .bg(card_bg)
            .shadow(action_pill_shadow())
            .child(
                img(self.empty_card_background())
                    .rounded(px(radius))
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(gpui::ObjectFit::Fill),
            )
            .child(div().absolute().inset_0().bg(rgba(0x0b0d1244)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .p(px(pad))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(if spec.compact { 10. } else { 16. }))
                    .when(spec.show_art, |col| {
                        col.child(
                            div()
                                .flex_1()
                                .min_h(px(0.))
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .children(
                                    art.map(|art| img(art).w(px(spec.art_w)).h(px(spec.art_h))),
                                ),
                        )
                    })
                    .child(buttons),
            )
            .into_any_element()
    }

    /// Purpose-built compact action tile for the `split.mixed` bottom strip so the full-size
    /// promo card is never squeezed into thumbnail dimensions.
    pub(super) fn render_compact_invite_strip_tile(
        &self,
        layout: GridLayout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let compact = compute_compact_strip_invite_layout(layout.tile_width, layout.tile_height);
        let icon_only = layout.tile_width < 136.;
        let pad = if compact { 6. } else { 8. };
        let gap = 6.;

        let make_pill =
            |id: &'static str, glyph: &'static str, label: &'static str, fill_h: bool| {
                div()
                    .id(id)
                    .min_w(px(0.))
                    .when(compact && !icon_only, |d| d.flex_1())
                    .when(icon_only, |d| d.w_full())
                    .when(!compact, |d| d.w_full())
                    .when(fill_h, |d| d.h_full())
                    .when(!fill_h, |d| {
                        d.h(px(
                            ((layout.tile_height - pad * 2. - gap) * 0.5).clamp(24., 36.)
                        ))
                    })
                    .px(px(if icon_only { 0. } else { 8. }))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(0xffffff1c))
                    .bg(rgba(0xffffff10))
                    .hover(|s| s.bg(rgba(0xffffff20)).border_color(rgba(0xffffff30)))
                    .active(|s| s.bg(rgba(0xffffff14)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-strong"))
                    .child(div().flex_none().flex().items_center().child(icon(
                        glyph,
                        if compact { 16. } else { 15. },
                        "--text-strong",
                    )))
                    .when(!icon_only, |d| {
                        d.child(div().min_w(px(0.)).truncate().child(label))
                    })
            };

        let invite = make_pill(
            "vstrip-invite",
            "voice_view_invite_button",
            if compact {
                dc_intl::tr("Invite")
            } else {
                dc_intl::tr("Invite to Voice")
            },
            compact,
        )
        .on_click(cx.listener(|this, _, _, cx| this.open_invite(cx)));

        let activity = make_pill(
            "vstrip-activity",
            "voice_view_activity",
            if compact {
                dc_intl::tr("Activities")
            } else {
                dc_intl::tr("Choose Activity")
            },
            compact,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.voice_activity_clicked(window, cx);
        }));

        let invite_el: AnyElement = if icon_only {
            self.with_tip(
                "vstrip-invite-tip",
                Tip::text(dc_intl::tr("Invite to Voice"), Side::Top),
                invite,
                cx,
            )
            .flex_1()
            .h_full()
            .into_any_element()
        } else {
            invite.into_any_element()
        };

        let activity_el: AnyElement = if icon_only {
            self.with_tip(
                "vstrip-activity-tip",
                Tip::text(dc_intl::tr("Choose Activity"), Side::Top),
                activity,
                cx,
            )
            .flex_1()
            .h_full()
            .into_any_element()
        } else {
            activity.into_any_element()
        };

        div()
            .flex_none()
            .w(px(layout.tile_width))
            .h(px(layout.tile_height))
            .p(px(pad))
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(0xffffff1a))
            .bg(focused::surface(true))
            .overflow_hidden()
            .flex()
            .when(compact, |d| d.flex_row().items_center().gap(px(gap)))
            .when(!compact, |d| {
                d.flex_col().items_center().justify_center().gap(px(gap))
            })
            .child(invite_el)
            .child(activity_el)
            .into_any_element()
    }

    /// Unified bottom strip for BOTH Stream Focus and Focused Participant views.
    /// Dispatches via `contract::strip_mode_for(user_count)`:
    /// - `CompactActionBar` (`<= 1` user): sleek Invite/Activity pill bar (no duplicate self-chip).
    /// - `ParticipantDock` (`2+` users): scrollable participant dock with speaking ring behind
    ///   avatar, red live dot, active selection rim, dual-source switching, and optional slim `+`
    ///   invite button.
    pub(super) fn render_unified_strip(
        &self,
        people: &[Participant],
        user_count: usize,
        width: f32,
        can_invite: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match strip_mode_for(user_count) {
            StripMode::CompactActionBar => self.render_compact_action_bar(width, can_invite, cx),
            StripMode::ParticipantDock => {
                self.render_participant_dock(people, width, can_invite, cx)
            }
        }
    }

    fn render_compact_action_bar(
        &self,
        width: f32,
        can_invite: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let make_chip =
            |id: &'static str, glyph: &'static str, label: &'static str, primary: bool| {
                div()
                    .id(id)
                    .min_w(px(0.))
                    .h(px(34.))
                    .px(px(14.))
                    .rounded_full()
                    .border_1()
                    .border_color(if primary {
                        rgba(0xffffff2c)
                    } else {
                        rgba(0xffffff1a)
                    })
                    .bg(if primary {
                        rgba(0xffffff18)
                    } else {
                        rgba(0xffffff0c)
                    })
                    .hover(|s| s.bg(rgba(0xffffff28)).border_color(rgba(0xffffff38)))
                    .active(|s| s.bg(rgba(0xffffff14)))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-strong"))
                    .child(div().flex_none().flex().items_center().child(icon(
                        glyph,
                        16.,
                        "--text-strong",
                    )))
                    .child(div().min_w(px(0.)).truncate().child(label))
            };

        let inner = div()
            .id("call-unified-action-bar")
            .max_w(px((width - 24.).max(1.)))
            .h(px(46.))
            .px(px(8.))
            .rounded_full()
            .border_1()
            .border_color(rgba(0xffffff20))
            .bg(rgba(0x14161ee8))
            .shadow(vec![gpui::BoxShadow {
                color: gpui::hsla(0., 0., 0., 0.38),
                offset: point(px(0.), px(8.)),
                blur_radius: px(22.),
                spread_radius: px(0.),
                inset: false,
            }])
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .when(can_invite, |d| {
                d.child(
                    make_chip(
                        "unified-strip-invite",
                        "voice_view_invite_button",
                        dc_intl::tr("Invite to Voice"),
                        true,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.open_invite(cx))),
                )
            })
            .child(
                make_chip(
                    "unified-strip-activity",
                    "voice_view_activity",
                    dc_intl::tr("Choose Activity"),
                    !can_invite,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.voice_activity_clicked(window, cx);
                })),
            );

        div()
            .w_full()
            .h(px(62.))
            .flex()
            .items_center()
            .justify_center()
            .child(inner)
            .into_any_element()
    }

    fn strip_source_target(
        &self,
        p: &Participant,
        kind: TileKind,
        selected: bool,
        element: gpui::Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user = p.tile.user;
        let key = strip_source_key(user, kind);
        let handle = self.stop(&key, cx);
        self.join("call-sources", keyboard::Nav::Tabs, &handle);
        let label = if kind == TileKind::Stream {
            dc_intl::format("+h0Z59", &[("username", p.tile.name.clone().into())])
        } else {
            p.tile.name.clone()
        };
        let target = element
            .id(SharedString::from(key))
            .aria_label(label)
            .cursor_pointer()
            .rounded(px(8.))
            .when(selected, |d| d.bg(rgba(0xffffff16)))
            .hover(|d| d.bg(color("--interactive-background-hover")))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if kind == TileKind::Stream {
                    let me = this.stores.current_user.as_ref().map(|u| u.id);
                    if Some(user) != me && this.video_stream_of(user).is_none() {
                        let (guild, channel) = this.vv.shown_call;
                        this.watch_stream_joining_with(guild, channel, user, false, cx);
                    } else {
                        this.focus_stream_tile(user, cx);
                    }
                    if this.vv.switcher.chooser_open {
                        this.vv.switcher.chooser_open = false;
                    }
                    return;
                }
                if this.vv.focus.tile == Some((user, kind)) {
                    this.back_to_grid(window, cx);
                } else {
                    this.vv.focus.click(user, kind);
                    if this.vv.switcher.chooser_open {
                        this.vv.switcher.chooser_open = false;
                        window.focus(&this.stop("tool-focus-members", cx), cx);
                    }
                    this.voice_view_moved(cx);
                    cx.notify();
                }
            }));
        keyboard::focusable(
            target,
            &handle,
            selected && self.modal_open() == 0,
            self.keyboard_mode(),
        )
        .into_any_element()
    }

    fn render_participant_dock(
        &self,
        people: &[Participant],
        width: f32,
        can_invite: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sources = HashMap::<Id, [Option<&Participant>; 2]>::new();
        for p in people {
            sources.entry(p.tile.user).or_default()[usize::from(p.tile.kind == TileKind::Stream)] =
                Some(p);
        }
        let mut entries: Vec<_> = sources.values().copied().collect();
        entries.sort_by_key(|pair| pair[0].or(pair[1]).unwrap().tile.user);

        let n = entries.len();
        let invite_reserve = if can_invite { STRIP_INVITE_SLOT_W } else { 0. };
        let span = (width - 24. - invite_reserve).max(1.);
        let cw = ((span + STRIP_GAP) / n.max(1) as f32 - STRIP_GAP)
            .clamp(152., 184.)
            .min(span);
        let pitch = cw + STRIP_GAP;
        let content = if n == 0 {
            0.
        } else {
            n as f32 * pitch - STRIP_GAP
        };
        let viewport = content.min(span);

        let mut reveal = None;
        let mut keyboard_reveal = None;
        let mut cards = Vec::with_capacity(n);

        for (i, [user, stream]) in entries.into_iter().enumerate() {
            let p = user.or(stream).unwrap();
            let id = p.tile.user;
            let selected = self.vv.focus.tile.filter(|(u, _)| *u == id).map(|(_, k)| k);
            if selected.is_some() {
                reveal = Some((id, i));
            }
            let mut has_focus = |kind| {
                self.keys
                    .stops
                    .has_focus(&self.stop(&strip_source_key(id, kind), cx))
            };
            if self.keyboard_mode() && (has_focus(TileKind::User) || has_focus(TileKind::Stream)) {
                keyboard_reveal = Some((id, i));
            }
            let is_live = stream.is_some_and(|s| !s.ended);
            let mut metrics = call_tile_bottom_layout(cw, 56., false, true);
            metrics.avatar_size = Size::Member;
            metrics.avatar_px = 32.;
            // Unique `tile_scope` + speaking ring strictly behind avatar inside `call_tile_bottom_avatar`.
            let avatar = div()
                .relative()
                .flex_none()
                .size(px(32.))
                .child(self.call_tile_bottom_avatar(
                    &p.user,
                    Some(self.vv.shown_call.0),
                    p.speaking,
                    p.playing_soundboard,
                    false,
                    metrics,
                    "voice-unified-strip",
                    cx,
                ))
                .when(is_live, |d| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(-2.))
                            .bottom(px(-2.))
                            .size(px(10.))
                            .rounded_full()
                            .bg(gpui::rgb(0xf23f42))
                            .border_2()
                            .border_color(focused::surface(true)),
                    )
                });

            let border = if selected.is_some() {
                rgba(0xffffff66)
            } else {
                tile_border_color(p.speaking, p.playing_soundboard, is_live, false)
            };
            let mut card = div()
                .flex_none()
                .w(px(cw))
                .h(px(56.))
                .flex()
                .items_center()
                .p(px(3.))
                .rounded(px(12.))
                .border_1()
                .bg(rgba(0x181b24eb))
                .shadow(vec![gpui::BoxShadow {
                    color: gpui::hsla(0., 0., 0., 0.24),
                    offset: point(px(0.), px(4.)),
                    blur_radius: px(12.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .border_color(border);

            let main = div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .flex()
                .items_center()
                .pl(px(7.))
                .gap(px(8.))
                .child(avatar)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .text_color(color("--text-strong"))
                        .text_size(px(13.))
                        .font_weight(FontWeight(600.))
                        .child(div().min_w(px(0.)).truncate().child(p.tile.name.clone()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .children(
                                    p.marks.tile().map(|glyph| {
                                        icon(glyph, 14., "--interactive-icon-default")
                                    }),
                                )
                                .when(video_tiles::shows_video(&p.tile), |d| {
                                    d.child(icon("dm_video", 14., "--interactive-icon-default"))
                                })
                                .when(p.speaking, |d| {
                                    d.child(icon("voice_view_channel", 14., "--status-speaking"))
                                })
                                .when(is_live, |d| {
                                    d.child(
                                        div()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight(700.))
                                            .text_color(gpui::rgb(0xff7278))
                                            .child(dc_intl::t("dI3q4h").to_uppercase()),
                                    )
                                }),
                        ),
                );

            card = card.child(self.strip_source_target(
                p,
                p.tile.kind,
                selected == Some(p.tile.kind),
                main,
                cx,
            ));

            if user.is_some()
                && let Some(s) = stream
            {
                card = card.child(
                    self.strip_source_target(
                        s,
                        TileKind::Stream,
                        selected == Some(TileKind::Stream),
                        div()
                            .flex_none()
                            .w(px(32.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("voice_view_stream", 18., "--interactive-icon-default")),
                        cx,
                    ),
                );
            }

            cards.push(card);
        }

        let strip = &self.vv.strip_state;
        if let Some((id, i)) = keyboard_reveal.or(reveal) {
            let key = (id, i, n, viewport.to_bits());
            if strip.revealed.replace(Some(key)) != Some(key) {
                let x = (i as f32 * pitch + (cw - viewport) * 0.5)
                    .clamp(0., (content - viewport).max(0.));
                strip.scroll.set_offset(point(px(-x), px(0.)));
            }
        }

        let scroller = div()
            .id("call-switcher")
            .parity("call-switcher")
            .w(px(viewport))
            .h(px(62.))
            .flex()
            .items_center()
            .gap(px(STRIP_GAP))
            .overflow_x_scroll()
            .track_scroll(&strip.scroll)
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(32.));
                if delta.y.abs() > delta.x.abs() {
                    let scroll = &this.vv.strip_state.scroll;
                    scroll.set_offset(point(scroll.offset().x + delta.y, px(0.)));
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .children(cards);

        div()
            .w_full()
            .h(px(62.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(STRIP_GAP))
            .child(scroller)
            .when(can_invite, |row| {
                let invite_plus = div()
                    .id("unified-strip-add-invite")
                    .aria_label(dc_intl::tr("Invite to Voice"))
                    .flex_none()
                    .w(px(36.))
                    .h(px(56.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(rgba(0xffffff1a))
                    .bg(rgba(0xffffff0e))
                    .hover(|s| s.bg(rgba(0xffffff1c)).border_color(rgba(0xffffff2c)))
                    .active(|s| s.bg(rgba(0xffffff12)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(icon("plus_small", 18., "--interactive-icon-default"))
                    .on_click(cx.listener(|this, _, _, cx| this.open_invite(cx)));
                row.child(self.with_tip(
                    "unified-strip-add-invite-tip",
                    Tip::text(dc_intl::tr("Invite to Voice"), Side::Top),
                    invite_plus,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// Themed `32x32` header chat button housing the crisp `voice_view_chat` icon, wired to the
    /// exact existing `voice-show-chat` click handler and keyboard tab stop.
    pub(super) fn render_header_chat_button(
        &self,
        channel: Id,
        in_popout: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let button = div()
            .id("voice-show-chat")
            .size(px(32.))
            .bg(rgba(0xffffff10))
            .border_1()
            .border_color(rgba(0xffffff1c))
            .hover(|s| s.bg(rgba(0xffffff22)).border_color(rgba(0xffffff2e)))
            .active(|s| s.bg(rgba(0xffffff2a)))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !in_popout
                    && let Some(guild) = this.guild_of_channel(channel)
                    && this.channel != Some(channel)
                {
                    this.select(guild, Some(channel));
                }
                this.vv.chat_open.insert(channel);
                if !this.stores.messages.contains_key(&channel) {
                    let _ = this
                        .requests
                        .send(crate::net::Request::LoadMessages { channel });
                }
                this.rebuild_rows();
                cx.notify();
            }))
            .child(icon("voice_view_chat", 18., "--interactive-icon-default"));
        self.header_stop(button, "voice-chat", cx)
            .rounded(px(8.))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_card_layout_matrix_is_responsive_and_bounded() {
        for w in (200..=900).step_by(25) {
            for h in (90..=600).step_by(30) {
                let tw = w as f32;
                let th = h as f32;
                let layout = compute_invite_card_layout(tw, th);
                assert_eq!(layout.stacked, tw < 430., "stacked mismatch at {tw}x{th}");
                if th < 185. || tw < 210. {
                    assert!(!layout.show_art, "art should hide at {tw}x{th}");
                    assert_eq!(layout.art_w, 0.);
                    assert_eq!(layout.art_h, 0.);
                }
                if layout.show_art {
                    assert!(layout.art_w > 0. && layout.art_h > 0.);
                    assert!(layout.art_w <= INVITE_ART_MAX_W + 0.01);
                    assert!(layout.art_h <= INVITE_ART_MAX_H + 0.01);
                    assert!(layout.art_w <= tw);
                    assert!(layout.art_h <= th);
                    let ratio = layout.art_w / layout.art_h;
                    assert!(
                        (ratio - INVITE_ART_ASPECT).abs() < 0.02,
                        "aspect drift at {tw}x{th}: {ratio}"
                    );
                }
            }
        }
        // Exact breakpoint boundaries
        assert!(compute_invite_card_layout(429., 360.).stacked);
        assert!(!compute_invite_card_layout(430., 360.).stacked);
        assert!(!compute_invite_card_layout(500., 184.).show_art);
        assert!(compute_invite_card_layout(500., 300.).show_art);
        // Wide roomy tile caps art at native dimensions
        let roomy = compute_invite_card_layout(900., 600.);
        assert!(!roomy.stacked);
        assert!(roomy.show_art);
        assert!((roomy.art_w - INVITE_ART_MAX_W).abs() < 0.01);
        assert!((roomy.art_h - INVITE_ART_MAX_H).abs() < 0.01);
    }

    #[test]
    fn strip_mode_dispatch_matches_user_count() {
        assert_eq!(strip_mode_for(0), StripMode::CompactActionBar);
        assert_eq!(strip_mode_for(1), StripMode::CompactActionBar);
        assert_eq!(strip_mode_for(2), StripMode::ParticipantDock);
        assert_eq!(strip_mode_for(5), StripMode::ParticipantDock);
    }

    #[test]
    fn tile_border_color_priority_order() {
        let streaming = tile_border_color(true, true, true, true);
        let soundboard = tile_border_color(true, true, false, true);
        let speaking = tile_border_color(true, false, false, true);
        let hovered = tile_border_color(false, false, false, true);
        let default = tile_border_color(false, false, false, false);

        assert_eq!(streaming, rgba(0xf23f42cc));
        assert_eq!(soundboard, rgba(0x5865f2e6));
        assert_eq!(speaking, rgba(0x23a55ae6));
        assert_eq!(hovered, rgba(0xffffff33));
        assert_eq!(default, rgba(0xffffff14));
        assert_ne!(streaming, soundboard);
        assert_ne!(soundboard, speaking);
        assert_ne!(speaking, hovered);
        assert_ne!(hovered, default);
    }

    #[test]
    fn compact_strip_invite_layout_thresholds() {
        assert!(compute_compact_strip_invite_layout(160., 90.));
        assert!(compute_compact_strip_invite_layout(189., 120.));
        assert!(compute_compact_strip_invite_layout(220., 103.));
        assert!(!compute_compact_strip_invite_layout(190., 104.));
        assert!(!compute_compact_strip_invite_layout(260., 140.));
    }
}
