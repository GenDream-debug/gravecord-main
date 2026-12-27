//! Compact inline chat card for `gravecord-vfx:v1:` shared voice recipes.
//!
//! Security invariants:
//! - Works with plugins off (not gated on `ExternalSoundboard`).
//! - Receiving or rendering a message NEVER applies an effect, fetches any URL, or writes a preset.
//! - **Try Now** runs local audition only (never changes outgoing TX).
//! - **Save to My Voices** persists a validated snapshot only on explicit click.

use super::super::{Root, color};
use crate::voice_fx::share::{SharedVoiceFx, VOICE_FX_SHARE_PREFIX, parse_voice_fx_share};
use dc_state::message::Message;
use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};

impl Root {
    pub(in crate::ui) fn voice_fx_message_accessory(
        &self,
        message: &Message,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !message.content.contains(VOICE_FX_SHARE_PREFIX) {
            return None;
        }
        let shared: SharedVoiceFx = parse_voice_fx_share(&message.content)?;
        let recipe = shared.to_recipe();
        let pills = recipe.parameter_pills();
        let msg_id = message.id;

        let recipe_try = recipe.clone();
        let recipe_save = recipe.clone();

        let try_btn = div()
            .id(SharedString::from(format!("vfx-card-try-{msg_id}")))
            .px(px(10.))
            .h(px(28.))
            .rounded(px(6.))
            .border_1()
            .border_color(color("--control-secondary-border-default"))
            .bg(color("--control-secondary-background-default"))
            .hover(|s| s.bg(color("--control-secondary-background-hover")))
            .text_size(px(12.))
            .font_weight(FontWeight(600.))
            .text_color(color("--control-secondary-text-default"))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(move |_this, _, _, cx| {
                let compiled = dc_voice::CompiledVoiceFx::compile(&recipe_try.params);
                dc_voice::prefs().processing.set_audition_voice_fx(Some(&compiled));
                dc_voice::prefs().processing.set_voice_fx_monitor(true);
                cx.notify();
            }))
            .child(dc_intl::tr("Try Now"));

        let save_btn = div()
            .id(SharedString::from(format!("vfx-card-save-{msg_id}")))
            .px(px(10.))
            .h(px(28.))
            .rounded(px(6.))
            .bg(color("--control-primary-background-default"))
            .hover(|s| s.bg(color("--control-primary-background-hover")))
            .text_size(px(12.))
            .font_weight(FontWeight(600.))
            .text_color(gpui::white())
            .flex()
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let mut store = crate::voice_fx::VoiceFxStore::load();
                store.upsert_saved(recipe_save.clone(), "chat_share", now_ms);
                this.show_toast(
                    dc_intl::tr("Saved voice recipe to My Voices."),
                    crate::ui::saved::ToastIcon::Bookmark,
                    cx,
                );
                cx.notify();
            }))
            .child(dc_intl::tr("Save to My Voices"));

        Some(
            div()
                .id(SharedString::from(format!("vfx-card-{msg_id}")))
                .mt(px(4.))
                .max_w(px(420.))
                .p(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(color("--border-subtle"))
                .bg(color("--background-surface-high"))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(20.))
                                .flex_shrink_0()
                                .child(shared.emoji.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight(600.))
                                        .text_color(color("--text-strong"))
                                        .child(shared.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(color("--text-muted"))
                                        .child(shared.category.clone()),
                                ),
                        ),
                )
                .when(!pills.is_empty(), |card| {
                    card.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .children(pills.into_iter().map(|pill| {
                                div()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .bg(color("--background-mod-subtle"))
                                    .text_size(px(11.))
                                    .text_color(color("--text-default"))
                                    .child(pill)
                            })),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(try_btn)
                        .child(save_btn),
                )
                .into_any_element(),
        )
    }
}
