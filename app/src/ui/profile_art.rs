//! Profile banner precedence, popout size and CDN routes (527212/851767/207634/486020).
use super::Root;
use dc_state::Id;
use serde_json::Value;
use std::sync::Arc;

/// CDN width requested for static user banners (`getUserBannerURL`, module 486020): `600` at 1x so
/// full-profile modals never upscale a `300px` thumbnail, scaling up to `1024` on HiDPI displays.
pub(super) fn banner_side(dpr: f32) -> u32 {
    super::cdn::side_for(600., dpr).clamp(600, 1024)
}

pub(super) fn banner_source(user: Id, guild: Option<Id>, body: &Value) -> Option<(String, String)> {
    banner_source_at(
        user,
        guild,
        body,
        banner_side(super::media_image::pixel_ratio()),
    )
}

pub(super) fn banner_source_at(
    user: Id,
    guild: Option<Id>,
    body: &Value,
    side: u32,
) -> Option<(String, String)> {
    let member = &body["guild_member_profile"];
    let member_guild = member["guild_id"]
        .as_str()
        .and_then(|id| id.parse::<Id>().ok());
    let scoped = guild
        .filter(|guild| Some(*guild) == member_guild)
        .zip(member["banner"].as_str());
    let own = if let Some((guild, hash)) = scoped {
        Some(format!(
            "https://cdn.discordapp.com/guilds/{guild}/users/{user}/banners/{hash}.png?size={side}"
        ))
    } else {
        body["user_profile"]["banner"]
            .as_str()
            .or_else(|| body["user"]["banner"].as_str())
            .map(|hash| format!("https://cdn.discordapp.com/banners/{user}/{hash}.png?size={side}"))
    };
    // Not in the pinned client: USRBG's banner in its place (`plugin_hooks/usrbg.rs`).
    let url = super::plugin_hooks::usrbg_banner(user, own.is_some()).or(own)?;
    Some((format!("profile-banner:{url}"), url))
}

/// The banner file of a user whose banner is animated (`a_`), asked for the way module 486020 (`getUserBannerURL`)
/// does: `webp` at a power-of-two size with `animated=true`.
pub(super) fn live_banner_source(
    user: Id,
    guild: Option<Id>,
    body: &Value,
    side: u32,
) -> Option<(String, String)> {
    let member = &body["guild_member_profile"];
    let member_guild = member["guild_id"]
        .as_str()
        .and_then(|id| id.parse::<Id>().ok());
    let scoped = guild
        .filter(|guild| Some(*guild) == member_guild)
        .zip(member["banner"].as_str());
    let (base, hash) = if let Some((guild, hash)) = scoped {
        (
            format!("https://cdn.discordapp.com/guilds/{guild}/users/{user}/banners/{hash}"),
            hash,
        )
    } else {
        let hash = body["user_profile"]["banner"]
            .as_str()
            .or_else(|| body["user"]["banner"].as_str())?;
        (
            format!("https://cdn.discordapp.com/banners/{user}/{hash}"),
            hash,
        )
    };
    // Not in the pinned client: USRBG's banner replaces this one (`plugin_hooks/usrbg.rs`).
    if super::plugin_hooks::usrbg_banner(user, true).is_some() {
        return None;
    }
    super::avatar_play::is_animated(hash).then(|| {
        (
            format!("banner-live:{base}:{side}"),
            super::avatar_play::animated_url(&base, side),
        )
    })
}

pub(super) fn local_banner_playback(
    key: &str,
    bytes: &[u8],
    width: f32,
    height: f32,
    scale: f32,
    reduced_motion: bool,
) -> Option<(String, (u32, u32))> {
    if reduced_motion || !super::local_cosmetics::assets::animated(bytes) {
        return None;
    }
    let scale = scale.max(1.);
    let (max_w, max_h) = super::perf::max_banner_pixels(scale);
    let pixels = (
        ((width * scale).round() as u32).clamp(1, max_w),
        ((height * scale).round() as u32).clamp(1, max_h),
    );
    Some((
        format!("local-banner-loop:{key}:{}x{}", pixels.0, pixels.1),
        pixels,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CallBannerSource {
    Local {
        key: String,
    },
    Guild {
        static_key: String,
        static_url: String,
        animated: Option<(String, String)>,
    },
    Global {
        static_key: String,
        static_url: String,
        animated: Option<(String, String)>,
    },
    Usrbg {
        key: String,
        url: String,
    },
}

/// Resolves the banner source for a call participant tile with strict priority:
/// local/shared override (`LocalCosmetics`) > guild member banner > global user banner > USRBG > none.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_call_banner_source(
    user: Id,
    guild: Option<Id>,
    local_banner_key: Option<String>,
    profile_body: Option<&Value>,
    usrbg_url: Option<String>,
    static_side: u32,
    live_side: u32,
) -> Option<CallBannerSource> {
    if let Some(key) = local_banner_key {
        return Some(CallBannerSource::Local { key });
    }
    if let Some(body) = profile_body {
        let member = &body["guild_member_profile"];
        let member_guild = member["guild_id"]
            .as_str()
            .and_then(|id| id.parse::<Id>().ok());
        let guild_hash = guild
            .filter(|guild| Some(*guild) == member_guild)
            .and_then(|_| member["banner"].as_str())
            .filter(|hash| !hash.is_empty());
        if let (Some(guild), Some(hash)) = (guild, guild_hash) {
            let base =
                format!("https://cdn.discordapp.com/guilds/{guild}/users/{user}/banners/{hash}");
            let static_url = format!("{base}.png?size={static_side}");
            let animated = super::avatar_play::is_animated(hash).then(|| {
                (
                    format!("banner-live:{base}:{live_side}"),
                    super::avatar_play::animated_url(&base, live_side),
                )
            });
            return Some(CallBannerSource::Guild {
                static_key: format!("profile-banner:{static_url}"),
                static_url,
                animated,
            });
        }
        let global_hash = body["user_profile"]["banner"]
            .as_str()
            .or_else(|| body["user"]["banner"].as_str())
            .filter(|hash| !hash.is_empty());
        if let Some(hash) = global_hash {
            let base = format!("https://cdn.discordapp.com/banners/{user}/{hash}");
            let static_url = format!("{base}.png?size={static_side}");
            let animated = super::avatar_play::is_animated(hash).then(|| {
                (
                    format!("banner-live:{base}:{live_side}"),
                    super::avatar_play::animated_url(&base, live_side),
                )
            });
            return Some(CallBannerSource::Global {
                static_key: format!("profile-banner:{static_url}"),
                static_url,
                animated,
            });
        }
    }
    usrbg_url.map(|url| CallBannerSource::Usrbg {
        key: format!("call-banner-usrbg:{url}"),
        url,
    })
}

/// Computes DPI-aware decoded banner dimensions capped by `perf::max_banner_pixels` while
/// preserving the exact tile aspect ratio so `ObjectFit::Cover` / `cover_aligned` never distort.
pub(super) fn call_tile_banner_pixels(width: f32, height: f32, scale: f32) -> (u32, u32) {
    let scale = scale.max(1.0);
    let w = (width.max(1.0) * scale).max(1.0);
    let h = (height.max(1.0) * scale).max(1.0);
    let (max_w, max_h) = super::perf::max_banner_pixels(scale);
    let factor = (max_w as f32 / w).min(max_h as f32 / h).min(1.0);
    (
        (w * factor).round().max(1.0) as u32,
        (h * factor).round().max(1.0) as u32,
    )
}

pub(super) fn call_banner_playback_key(scope: &str, base_key: &str, pixels: (u32, u32)) -> String {
    format!(
        "call-banner-loop:{scope}:{base_key}:{}x{}",
        pixels.0, pixels.1
    )
}

pub(super) fn should_animate_call_banner(
    is_local: bool,
    reduced_motion: bool,
    animate_gifs: bool,
    bytes: &[u8],
) -> bool {
    !reduced_motion && (is_local || animate_gifs) && super::local_cosmetics::assets::animated(bytes)
}

/// Subtle bottom vertical gradient scrim keeping bottom-left avatars, username pills, and action
/// buttons crisp over bright/white banners while leaving the top ~54% untouched.
pub(super) fn call_tile_banner_scrim(radius: f32) -> gpui::AnyElement {
    use gpui::{IntoElement, Styled, div, hsla, linear_color_stop, linear_gradient, px};
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(gpui::relative(0.46))
        .rounded_b(px(radius))
        .bg(linear_gradient(
            180.,
            linear_color_stop(hsla(0., 0., 0., 0.), 0.),
            linear_color_stop(hsla(0., 0., 0., 0.68), 1.),
        ))
        .into_any_element()
}

impl Root {
    /// The playing banner of a profile shown in a `width` x `height` box, or `None` when it is still. A profile card
    /// plays its banner whenever it is shown (module 891522 draws it as hovered).
    pub(super) fn live_banner(
        &self,
        user: Id,
        width: f32,
        height: f32,
        cx: &mut gpui::Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.live_banner_in(user, self.guild, width, height, cx)
    }

    pub(super) fn live_banner_in(
        &self,
        user: Id,
        guild: Option<Id>,
        width: f32,
        height: f32,
        cx: &mut gpui::Context<Self>,
    ) -> Option<gpui::AnyElement> {
        use gpui::{IntoElement, ParentElement, Styled, div};
        let scale = self.ui_scale.get();
        let side = super::avatar_play::file_side(width, scale);
        // Local banners keep their own animation clock at each rendered size.
        // Leave focus/visibility to the tile renderer, including detached profile views.
        if let Some((key, image)) = self.local_media(user, "banner") {
            let (playback, pixels) = local_banner_playback(
                &key,
                image.bytes(),
                width,
                height,
                scale,
                super::motion::reduced(),
            )?;
            return Some(
                div()
                    .absolute()
                    .inset_0()
                    .size_full()
                    .child(self.gif_art_pixels(&playback, image, pixels, 0., None, cx))
                    .into_any_element(),
            );
        }
        let (key, url) = {
            let body = self.fetched.get(&format!("profile:{user}"))?;
            live_banner_source(user, guild, body, side)?
        };
        let always = super::plugin_hooks::always_animate(super::plugin_hooks::AnimatePart::Icons);
        let focused = super::motion::effective_focus(
            super::motion::window_active(),
            super::motion::window_visible(),
            always && !super::voice_video::is_fake_unfocused(),
        );
        if !super::avatar_play::should_animate(
            focused,
            true,
            super::motion::reduced(),
            true,
            self.pref_on("animate_gifs", true),
        ) {
            return None;
        }
        let Some(image) = self.images.get(&key).cloned() else {
            self.want_image(key, url, cx);
            return None;
        };
        let pixels = (
            (width * scale).round() as u32,
            (height * scale).round() as u32,
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .size_full()
                .child(self.gif_art_pixels(&key, image, pixels, 0., None, cx))
                .into_any_element(),
        )
    }

    pub(super) fn profile_banner_image(&self, user: Id) -> Option<Arc<gpui::Image>> {
        self.profile_banner_image_in(user, self.guild)
    }

    pub(super) fn profile_banner_image_in(
        &self,
        user: Id,
        guild: Option<Id>,
    ) -> Option<Arc<gpui::Image>> {
        if let Some((_, image)) = self.local_media(user, "banner") {
            return Some(image);
        }
        let body = self.fetched.get(&format!("profile:{user}"))?;
        let side = banner_side(super::media_image::pixel_ratio());
        let (key, _) = banner_source_at(user, guild, body, side)?;
        self.images.get(&key).cloned().or_else(|| {
            // Keep showing a previously fetched 1x/HiDPI variant while moving across monitors.
            let fallback = if side == 600 { 1024 } else { 600 };
            let (fb_key, _) = banner_source_at(user, guild, body, fallback)?;
            self.images.get(&fb_key).cloned()
        })
    }

    /// Full-tile static or animated profile banner layer for call participant tiles.
    /// Never paints a redundant static `img()` underneath an animated `gif_art_pixels` tile.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_tile_banner_layer(
        &self,
        user: Id,
        guild: Option<Id>,
        scope: &str,
        width: f32,
        height: f32,
        radius: f32,
        cx: &mut gpui::Context<Self>,
    ) -> Option<gpui::AnyElement> {
        use gpui::{IntoElement, ObjectFit, ParentElement, Styled, StyledImage, div, img, px};
        let local_banner_key = self.local_media(user, "banner").map(|(key, _)| key);
        let profile_body = self.fetched.get(&format!("profile:{user}"));
        let usrbg_url = super::plugin_hooks::usrbg_banner(user, false);
        let scale = self.ui_scale.get().max(1.0);
        let static_side = banner_side(scale);
        let live_side = super::avatar_play::file_side(width.min(600.0), scale);
        let source = resolve_call_banner_source(
            user,
            guild,
            local_banner_key,
            profile_body,
            usrbg_url,
            static_side,
            live_side,
        )?;
        let reduced = super::motion::reduced();
        let animate_gifs = self.pref_on("animate_gifs", true);
        let pixels = call_tile_banner_pixels(width, height, scale);
        let static_el = |image: Arc<gpui::Image>| {
            img(image)
                .absolute()
                .inset_0()
                .size_full()
                .rounded(px(radius))
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        };
        let mut animated_el = |playback_key: String, image: Arc<gpui::Image>| {
            div()
                .absolute()
                .inset_0()
                .size_full()
                .child(self.gif_art_pixels(&playback_key, image, pixels, radius, None, cx))
                .into_any_element()
        };
        match source {
            CallBannerSource::Local { key } => {
                let image = self.images.get(&key)?.clone();
                if should_animate_call_banner(true, reduced, animate_gifs, image.bytes()) {
                    let playback = call_banner_playback_key(scope, &key, pixels);
                    Some(animated_el(playback, image))
                } else {
                    Some(static_el(image))
                }
            }
            CallBannerSource::Guild {
                static_key,
                static_url,
                animated,
            }
            | CallBannerSource::Global {
                static_key,
                static_url,
                animated,
            } => {
                let fallback_static = || {
                    self.images.get(&static_key).cloned().or_else(|| {
                        let body = self.fetched.get(&format!("profile:{user}"))?;
                        let fallback_side = if static_side == 600 { 1024 } else { 600 };
                        let (fb_key, _) = banner_source_at(user, guild, body, fallback_side)?;
                        self.images.get(&fb_key).cloned()
                    })
                };
                if let Some((live_key, live_url)) = animated
                    && !reduced
                    && animate_gifs
                {
                    if let Some(live_img) = self.images.get(&live_key).cloned() {
                        if super::local_cosmetics::assets::animated(live_img.bytes()) {
                            let playback = call_banner_playback_key(scope, &live_key, pixels);
                            return Some(animated_el(playback, live_img));
                        }
                        return Some(static_el(live_img));
                    }
                    self.want_image(live_key, live_url, cx);
                    return fallback_static().map(static_el);
                }
                if let Some(image) = fallback_static() {
                    return Some(static_el(image));
                }
                self.want_image(static_key, static_url, cx);
                None
            }
            CallBannerSource::Usrbg { key, url } => {
                let Some(image) = self.images.get(&key).cloned() else {
                    self.want_image(key, url, cx);
                    return None;
                };
                if should_animate_call_banner(false, reduced, animate_gifs, image.bytes()) {
                    let playback = call_banner_playback_key(scope, &key, pixels);
                    Some(animated_el(playback, image))
                } else {
                    Some(static_el(image))
                }
            }
        }
    }

    /// Collects image IDs currently cached for active call participants' banners so LRU eviction
    /// never drops visible call-tile banners during an active call.
    pub(super) fn active_call_banner_image_ids(&self) -> Vec<u64> {
        let mut ids = Vec::new();
        let scale = self.ui_scale.get().max(1.0);
        let static_side = banner_side(scale);
        let mut push_user = |user: Id, guild: Option<Id>| {
            let local_key = self.local_media(user, "banner").map(|(k, _)| k);
            let body = self.fetched.get(&format!("profile:{user}"));
            let usrbg = super::plugin_hooks::usrbg_banner(user, false);
            for live_side in [
                super::avatar_play::file_side(600.0, scale),
                super::avatar_play::file_side(300.0, scale),
            ] {
                if let Some(source) = resolve_call_banner_source(
                    user,
                    guild,
                    local_key.clone(),
                    body,
                    usrbg.clone(),
                    static_side,
                    live_side,
                ) {
                    match source {
                        CallBannerSource::Local { key } | CallBannerSource::Usrbg { key, .. } => {
                            if let Some(id) = self.images.peek_id(&key) {
                                ids.push(id);
                            }
                        }
                        CallBannerSource::Guild {
                            static_key,
                            animated,
                            ..
                        }
                        | CallBannerSource::Global {
                            static_key,
                            animated,
                            ..
                        } => {
                            if let Some(id) = self.images.peek_id(&static_key) {
                                ids.push(id);
                            }
                            if let Some((live_key, _)) = animated
                                && let Some(id) = self.images.peek_id(&live_key)
                            {
                                ids.push(id);
                            }
                        }
                    }
                }
            }
        };
        if let Some(call) = self.call.as_ref() {
            let guild = (call.guild != 0).then_some(call.guild);
            for state in self.stores.voice_members(call.guild, call.channel) {
                push_user(state.user_id, guild);
            }
        }
        let (shown_guild, shown_channel) = self.vv.shown_call;
        if shown_channel != 0 {
            let guild = (shown_guild != 0).then_some(shown_guild);
            for state in self.stores.voice_members(shown_guild, shown_channel) {
                push_user(state.user_id, guild);
            }
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn banners_use_only_the_matching_guild_override_and_fall_back_to_global() {
        let mut body = json!({"user_profile":{"banner":"global"},
            "guild_member_profile":{"guild_id":"9", "banner":"server"}});
        assert_eq!(
            banner_source_at(3, Some(9), &body, 600).unwrap().1,
            "https://cdn.discordapp.com/guilds/9/users/3/banners/server.png?size=600"
        );
        let global = "https://cdn.discordapp.com/banners/3/global.png?size=600";
        assert_eq!(banner_source_at(3, Some(10), &body, 600).unwrap().1, global);
        assert_eq!(banner_source_at(3, None, &body, 600).unwrap().1, global);
        body["guild_member_profile"]["banner"] = Value::Null;
        assert_eq!(banner_source_at(3, Some(9), &body, 600).unwrap().1, global);
        body["user_profile"]["banner"] = Value::Null;
        assert!(banner_source_at(3, Some(9), &body, 600).is_none());
        assert_eq!(banner_side(1.0), 600);
        assert_eq!(banner_side(1.25), 1024);
        assert_eq!(banner_side(2.0), 1024);
    }

    #[test]
    fn call_banner_priority_respects_local_guild_global_usrbg_and_plugins_off() {
        let body = json!({
            "user_profile": { "banner": "a_global" },
            "guild_member_profile": { "guild_id": "9", "banner": "guild_static" }
        });
        // 1. Local override wins when LocalCosmetics provides it.
        assert_eq!(
            resolve_call_banner_source(
                3,
                Some(9),
                Some("local-art:3:banner:1".into()),
                Some(&body),
                Some("https://usrbg.example/3.gif".into()),
                600,
                512,
            ),
            Some(CallBannerSource::Local {
                key: "local-art:3:banner:1".into(),
            })
        );
        // 2. Guild member banner wins over global banner when guild matches.
        match resolve_call_banner_source(3, Some(9), None, Some(&body), None, 600, 512) {
            Some(CallBannerSource::Guild {
                static_url,
                animated,
                ..
            }) => {
                assert_eq!(
                    static_url,
                    "https://cdn.discordapp.com/guilds/9/users/3/banners/guild_static.png?size=600"
                );
                assert!(animated.is_none());
            }
            other => panic!("expected guild banner, got {other:?}"),
        }
        // 3. Global animated banner is used when guild differs or is absent.
        match resolve_call_banner_source(3, Some(10), None, Some(&body), None, 600, 512) {
            Some(CallBannerSource::Global {
                static_url,
                animated,
                ..
            }) => {
                assert_eq!(
                    static_url,
                    "https://cdn.discordapp.com/banners/3/a_global.png?size=600"
                );
                assert!(animated.is_some());
            }
            other => panic!("expected global banner, got {other:?}"),
        }
        // 4. USRBG fallback when no native banner exists.
        let empty = json!({"user_profile": {"banner": null}});
        assert_eq!(
            resolve_call_banner_source(
                3,
                None,
                None,
                Some(&empty),
                Some("https://usrbg.example/3.png".into()),
                600,
                512,
            ),
            Some(CallBannerSource::Usrbg {
                key: "call-banner-usrbg:https://usrbg.example/3.png".into(),
                url: "https://usrbg.example/3.png".into(),
            })
        );
        // 5. plugins-off isolation: no local key, no USRBG, no native banner -> None.
        assert_eq!(
            resolve_call_banner_source(3, None, None, Some(&empty), None, 600, 512),
            None
        );
        // Global `user.banner` fallback works even when `user_profile.banner` is absent.
        let user_only = json!({"user": {"banner": "a_useronly"}});
        assert!(live_banner_source(3, None, &user_only, 512).is_some());
    }

    #[test]
    fn call_tile_banner_pixels_preserves_aspect_ratio_within_budget() {
        let (max_w, max_h) = super::super::perf::max_banner_pixels(1.0);
        let (w, h) = call_tile_banner_pixels(640.0, 360.0, 1.0);
        assert!(w <= max_w && h <= max_h);
        let ratio = w as f32 / h as f32;
        assert!((ratio - (16.0 / 9.0)).abs() < 0.03, "ratio={ratio}");

        let (sw, sh) = call_tile_banner_pixels(160.0, 90.0, 1.0);
        assert_eq!((sw, sh), (160, 90));
    }

    #[test]
    fn should_animate_call_banner_routes_animated_vs_static() {
        use image::{ImageEncoder as _, RgbaImage};
        let mut gif_bytes = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif_bytes);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            let frames = [0u8, 255u8].into_iter().map(|v| {
                image::Frame::from_parts(
                    RgbaImage::from_pixel(2, 2, image::Rgba([v, 0, 0, 255])),
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(50, 1),
                )
            });
            enc.encode_frames(frames).unwrap();
        }
        let mut png_bytes = Vec::new();
        let img = RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        image::codecs::png::PngEncoder::new(&mut png_bytes)
            .write_image(img.as_raw(), 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();

        assert!(should_animate_call_banner(true, false, false, &gif_bytes));
        assert!(!should_animate_call_banner(true, true, true, &gif_bytes));
        assert!(should_animate_call_banner(false, false, true, &gif_bytes));
        assert!(!should_animate_call_banner(false, false, false, &gif_bytes));
        assert!(!should_animate_call_banner(true, false, true, &png_bytes));
    }
}
