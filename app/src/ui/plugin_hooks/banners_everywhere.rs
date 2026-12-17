//! BannersEverywhere (`src/equicordplugins/bannersEverywhere/index.tsx`, GPL-3.0-or-later):
//! renders profile / USRBG banners behind member list and DM list rows.

use super::super::Root;
use super::super::profile_art::banner_source;
use crate::plugins::State;
use crate::plugins::banners_everywhere::{banner_url_for, should_show_banner};
use dc_state::{Id, User};
use gpui::{
    AnyElement, Context, IntoElement, ObjectFit, ParentElement, Styled, div, img,
    linear_color_stop, linear_gradient, prelude::*, px, rgba,
};
use serde_json::Value;

const ID: &str = "BannersEverywhere";

pub(in crate::ui) fn should_animate_row_banner(
    is_local: bool,
    cfg_animate: bool,
    always_animate_icons: bool,
    reduced_motion: bool,
    bytes: &[u8],
) -> bool {
    !reduced_motion
        && (is_local || cfg_animate || always_animate_icons)
        && super::super::local_cosmetics::assets::animated(bytes)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct Config {
    pub animate: bool,
    pub prefer_nameplate: bool,
}

fn read_in(state: &State) -> Option<Config> {
    if !state.is_on(ID) {
        return None;
    }
    let animate = state.value(ID, "animate") == Value::Bool(true);
    let prefer_nameplate = state.value(ID, "preferNameplate") == Value::Bool(true);
    Some(Config {
        animate,
        prefer_nameplate,
    })
}

pub(in crate::ui) fn config() -> Option<Config> {
    if crate::plugins::bypassed() {
        return None;
    }
    crate::plugins::with(read_in)
}

impl Root {
    fn resolved_row_banner(
        &self,
        user: &User,
        guild: Option<Id>,
        animate: bool,
    ) -> Option<(String, String, bool)> {
        if let Some((key, _)) = self.local_media(user.id, "banner") {
            return Some((key, String::new(), true));
        }
        let body = self.fetched.get(&format!("profile:{}", user.id));
        if let Some(body) = body
            && let Some((key, raw_url)) = banner_source(user.id, guild, body)
        {
            if animate
                && let Some((live_key, live_url)) =
                    super::super::profile_art::live_banner_source(user.id, guild, body, 300)
            {
                return Some((live_key, live_url, false));
            }
            let url = banner_url_for(&raw_url, animate);
            let _ = key;
            return Some((format!("banners-everywhere:{url}"), url, false));
        }
        let usrbg = super::usrbg_banner(user.id, false)?;
        let url = banner_url_for(&usrbg, animate);
        Some((format!("banners-everywhere:{url}"), url, false))
    }

    pub(in crate::ui) fn banners_everywhere_suppresses_nameplate(
        &self,
        user: &User,
        guild: Option<Id>,
    ) -> bool {
        let Some(cfg) = config() else {
            return false;
        };
        if cfg.prefer_nameplate {
            return false;
        }
        self.resolved_row_banner(user, guild, cfg.animate).is_some()
    }

    /// Background banner layer for a member list or DM list row.
    pub(in crate::ui) fn banners_everywhere_layer(
        &self,
        user: &User,
        guild: Option<Id>,
        hovered: bool,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let cfg = config()?;
        let (key, url, is_local) = self.resolved_row_banner(user, guild, cfg.animate)?;
        let has_nameplate = self.local_plate(user).is_some() && !super::declutter::hides_nameplate();
        if !should_show_banner(true, has_nameplate, cfg.prefer_nameplate) {
            return None;
        }
        let image = self.images.get(&key).cloned();
        if image.is_none() && !url.is_empty() {
            self.want_image(key.clone(), url.clone(), cx);
        }
        let always_animate_icons = super::always_animate(super::AnimatePart::Icons);
        let reduced_motion = super::super::motion::reduced();
        let animated = image.as_ref().is_some_and(|pic| {
            should_animate_row_banner(
                is_local,
                cfg.animate,
                always_animate_icons,
                reduced_motion,
                pic.bytes(),
            )
        });
        let scale = self.ui_scale.get().max(1.);
        let pixels = (
            ((240. * scale).round() as u32).max(1),
            ((44. * scale).round() as u32).max(1),
        );
        let overlay_alpha: u32 = if selected || hovered { 0x66 } else { 0x99 };
        let left_fade = rgba((overlay_alpha + 0x20).min(0xe8));
        let right_fade = rgba(overlay_alpha / 2);
        let media = image.map(|pic| {
            if animated {
                div()
                    .relative()
                    .size_full()
                    .opacity(if hovered || selected { 0.85 } else { 0.65 })
                    .child(
                        img(pic.clone())
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    )
                    .child(self.gif_art_pixels(
                        &format!("banners-everywhere-loop:{key}:{}x{}", pixels.0, pixels.1),
                        pic,
                        pixels,
                        0.,
                        None,
                        cx,
                    ))
                    .into_any_element()
            } else {
                img(pic)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .opacity(if hovered || selected { 0.85 } else { 0.65 })
                    .into_any_element()
            }
        });
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .overflow_hidden()
                .rounded(px(8.))
                .children(media)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(left_fade, 0.),
                            linear_color_stop(right_fade, 1.),
                        )),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn off_state_and_switches_follow_banners_everywhere() {
        let mut state = State::default();
        assert_eq!(read_in(&state), None);
        state.set_enabled(ID, true);
        assert_eq!(
            read_in(&state),
            Some(Config {
                animate: false,
                prefer_nameplate: false,
            })
        );
        state.set_value(ID, "animate", &json!(true));
        state.set_value(ID, "preferNameplate", &json!(true));
        assert_eq!(
            read_in(&state),
            Some(Config {
                animate: true,
                prefer_nameplate: true,
            })
        );
    }

    #[test]
    fn local_and_shared_animated_banners_animate_even_when_switch_is_off_and_static_stay_static() {
        use image::{ImageEncoder as _, RgbaImage};

        let mut gif_bytes = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif_bytes);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            let frames = [0u8, 255u8].into_iter().map(|shade| {
                image::Frame::from_parts(
                    RgbaImage::from_pixel(2, 2, image::Rgba([shade, 0, 0, 255])),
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

        // Local/shared animated banners animate even when `BannersEverywhere.animate == false`.
        assert!(should_animate_row_banner(
            true,
            false,
            false,
            false,
            &gif_bytes
        ));
        // Reduced motion still stops row animation.
        assert!(!should_animate_row_banner(
            true,
            false,
            false,
            true,
            &gif_bytes
        ));
        // Static banners stay static even when local/shared.
        assert!(!should_animate_row_banner(
            true,
            true,
            true,
            false,
            &png_bytes
        ));
        // Non-local banners follow `cfg.animate` or `AlwaysAnimate::Icons`.
        assert!(!should_animate_row_banner(
            false,
            false,
            false,
            false,
            &gif_bytes
        ));
        assert!(should_animate_row_banner(
            false,
            true,
            false,
            false,
            &gif_bytes
        ));
        assert!(should_animate_row_banner(
            false,
            false,
            true,
            false,
            &gif_bytes
        ));
    }
}
