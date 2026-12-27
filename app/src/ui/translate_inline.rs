//! Built-in 1-click Inline Message Translator (works with all plugins OFF).
//!
//! Sends requests through `Request::InlineTranslate`, which uses `dc_http::plain::client()`
//! (STRICTLY zero Discord auth headers, tokens, or cookies). Translations are cached in memory
//! per message ID so scrolling never re-fetches, and rendered as a sleek collapsible callout
//! directly beneath the message.

use super::{Root, color, saved::ToastIcon};
use crate::net::Request;
use dc_state::{Id, Message};
use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;

const STORAGE_KEY: &str = "chat.inline_translate_target";
const KEY_PREFIX: &str = "inline-translate:";

pub(in crate::ui) const TARGET_LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("it", "Italian"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh-CN", "Chinese"),
    ("ru", "Russian"),
    ("pl", "Polish"),
    ("nl", "Dutch"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct InlineTranslateConfig {
    target_lang: String,
}

impl Default for InlineTranslateConfig {
    fn default() -> Self {
        Self {
            target_lang: "en".to_owned(),
        }
    }
}

pub(in crate::ui) fn target_lang() -> String {
    let cfg: InlineTranslateConfig = crate::storage::get_typed_or_default(STORAGE_KEY);
    let trimmed = cfg.target_lang.trim();
    if TARGET_LANGUAGES.iter().any(|(code, _)| *code == trimmed) {
        trimmed.to_owned()
    } else {
        "en".to_owned()
    }
}

pub(in crate::ui) fn set_target_lang(code: &str) {
    let clean = if TARGET_LANGUAGES.iter().any(|(c, _)| *c == code) {
        code.to_owned()
    } else {
        "en".to_owned()
    };
    let val =
        serde_json::to_value(InlineTranslateConfig { target_lang: clean }).unwrap_or_default();
    crate::storage::set(STORAGE_KEY, val);
}

fn lang_label(code: &str) -> String {
    TARGET_LANGUAGES
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(code))
        .map(|(_, name)| (*name).to_owned())
        .or_else(|| {
            crate::plugins::translate_ext::LANGUAGES
                .iter()
                .find(|(c, _)| c.eq_ignore_ascii_case(code))
                .map(|(_, name)| (*name).to_owned())
        })
        .unwrap_or_else(|| code.to_owned())
}

#[derive(Clone)]
enum Entry {
    Loading {
        original: String,
    },
    Ready {
        original: String,
        translated: String,
        src_lang: String,
        collapsed: bool,
    },
}

thread_local! {
    static CACHE: RefCell<HashMap<Id, Entry>> = RefCell::new(HashMap::new());
}

impl Root {
    /// Starts an inline translation for `msg_id` using the configured target language.
    /// Cached translations are expanded immediately without re-fetching.
    pub(in crate::ui) fn start_inline_translate(
        &mut self,
        msg_id: Id,
        content: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return;
        }
        let already = CACHE.with(|cell| {
            let mut map = cell.borrow_mut();
            if let Some(entry) = map.get_mut(&msg_id) {
                match entry {
                    Entry::Loading { original } if original == &content => return true,
                    Entry::Ready {
                        original,
                        collapsed,
                        ..
                    } if original == &content => {
                        *collapsed = false;
                        return true;
                    }
                    _ => {}
                }
            }
            map.insert(
                msg_id,
                Entry::Loading {
                    original: content.clone(),
                },
            );
            false
        });
        if already {
            cx.notify();
            return;
        }
        let target = target_lang();
        let _ = self.requests.send(Request::InlineTranslate {
            key: format!("{KEY_PREFIX}{msg_id}"),
            target,
            text: content,
        });
        cx.notify();
    }

    /// Handles `Update::Fetched` replies for `inline-translate:<id>`.
    pub(in crate::ui) fn inline_translate_fetched(
        &mut self,
        key: &str,
        body: &Value,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id_str) = key.strip_prefix(KEY_PREFIX) else {
            return false;
        };
        let Ok(msg_id) = id_str.parse::<Id>() else {
            return true;
        };
        if body["ok"].as_bool() == Some(true)
            && let Some(text) = body["text"].as_str()
        {
            let src = body["src"].as_str().unwrap_or("auto").to_owned();
            CACHE.with(|cell| {
                let mut map = cell.borrow_mut();
                let original = match map.get(&msg_id) {
                    Some(Entry::Loading { original }) => original.clone(),
                    Some(Entry::Ready { original, .. }) => original.clone(),
                    None => String::new(),
                };
                map.insert(
                    msg_id,
                    Entry::Ready {
                        original,
                        translated: text.to_owned(),
                        src_lang: src,
                        collapsed: false,
                    },
                );
            });
        } else {
            CACHE.with(|cell| {
                cell.borrow_mut().remove(&msg_id);
            });
            self.show_toast(
                "Translation unavailable (offline or rate-limited).",
                ToastIcon::Clock,
                cx,
            );
        }
        cx.notify();
        true
    }

    /// Renders a sleek collapsible translated callout directly beneath `message`.
    pub(in crate::ui) fn inline_translate_callout(
        &self,
        message: &Message,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let msg_id = message.id;
        let entry = CACHE.with(|cell| cell.borrow().get(&msg_id).cloned())?;
        match entry {
            Entry::Loading { original } if original == message.content => Some(
                div()
                    .mt(px(4.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_l_2()
                    .border_color(color("--border-subtle"))
                    .bg(color("--background-surface-high"))
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child("Translating…")
                    .into_any_element(),
            ),
            Entry::Ready {
                original,
                translated,
                src_lang,
                collapsed,
            } if original == message.content => {
                let from_name = lang_label(&src_lang);
                if collapsed {
                    return Some(
                        div()
                            .id(SharedString::from(format!("inline-tr-show-{msg_id}")))
                            .mt(px(4.))
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .bg(color("--background-mod-subtle"))
                            .cursor_pointer()
                            .hover(|s| s.bg(color("--interactive-background-hover")))
                            .text_size(px(11.))
                            .text_color(color("--text-subtle"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                CACHE.with(|cell| {
                                    if let Some(Entry::Ready { collapsed, .. }) =
                                        cell.borrow_mut().get_mut(&msg_id)
                                    {
                                        *collapsed = false;
                                    }
                                });
                                cx.notify();
                            }))
                            .child(format!("Show translation ({from_name})"))
                            .into_any_element(),
                    );
                }
                Some(
                    div()
                        .mt(px(4.))
                        .max_w(px(680.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .border_l_2()
                        .bg(color("--background-surface-high"))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .line_height(px(18.))
                                .text_color(color("--text-default"))
                                .child(translated),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .text_size(px(11.))
                                .text_color(color("--text-muted"))
                                .child(format!("Translated from {from_name}"))
                                .child("·")
                                .child(
                                    div()
                                        .id(SharedString::from(format!("inline-tr-hide-{msg_id}")))
                                        .cursor_pointer()
                                        .font_weight(FontWeight(500.))
                                        .text_color(color("--text-link"))
                                        .hover(|s| s.underline())
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            CACHE.with(|cell| {
                                                if let Some(Entry::Ready { collapsed, .. }) =
                                                    cell.borrow_mut().get_mut(&msg_id)
                                                {
                                                    *collapsed = true;
                                                }
                                            });
                                            cx.notify();
                                        }))
                                        .child("Hide"),
                                )
                                .child("·")
                                .child(
                                    div()
                                        .id(SharedString::from(format!("inline-tr-close-{msg_id}")))
                                        .cursor_pointer()
                                        .text_color(color("--text-muted"))
                                        .hover(|s| s.text_color(color("--text-strong")))
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            CACHE.with(|cell| {
                                                cell.borrow_mut().remove(&msg_id);
                                            });
                                            cx.notify();
                                        }))
                                        .child("Dismiss"),
                                ),
                        )
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }
}
