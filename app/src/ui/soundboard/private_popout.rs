//! Unified Soundboard Studio popout combining:
//! - `My Sounds` (unlimited private library, category pills, drag-and-drop import)
//! - `Online` (GIF-picker-style online soundboard search & 1-click save)
//! - `★ Favorites` (private favorites + optional server favorites section)
//! - `Server Sounds` (seamless mount for the existing guild/default soundboard picker)
//! Plus the sticky 2-row studio footer (`render_mixer_bar`).

use super::mixer_bar::render_mixer_bar;
use super::slider::SliderBoundsMap;
use super::tile::{ActionTooltip, DynamicTooltip, render_sound_tile};
use crate::editor::Editor;
use crate::soundboard::contract::{
    CallEventSlotKind, HotkeyCombo, PrivateSoundEntry, PrivateSoundLibrary,
    SoundboardPlaybackSnapshot, SoundboardPopoutTab, SoundboardUiAction, is_builtin_category,
};
use crate::soundboard::hotkeys::format_hotkey;
use crate::ui::{color, icon};
use gpui::{
    AnyElement, Context, Entity, ExternalPaths, FontWeight, IntoElement, MouseButton, ScrollHandle,
    SharedString, Window, div, prelude::*, px, rgba,
};

/// Returns `"All"` followed by unique categories from `lib.categories` and any sound entries.
/// Filters out accidental empty or single-character categories that contain 0 sounds.
pub fn all_categories(lib: &PrivateSoundLibrary) -> Vec<String> {
    let mut out = vec!["All".to_owned()];
    let mut push_unique = |raw: &str, require_sound: bool| {
        let clean = raw.trim();
        if clean.is_empty() {
            return;
        }
        if require_sound && clean.chars().count() <= 1 {
            let has_sound = lib
                .sounds
                .iter()
                .any(|s| s.category.trim().eq_ignore_ascii_case(clean));
            if !has_sound {
                return;
            }
        }
        if !out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(clean))
        {
            out.push(clean.to_owned());
        }
    };
    for cat in &lib.categories {
        push_unique(cat, true);
    }
    for sound in &lib.sounds {
        push_unique(&sound.category, false);
    }
    out
}

/// Filters private sounds according to active tab, selected category, and search query.
/// Matches name, category, emoji, or formatted hotkey label case-insensitively.
pub fn filter_private_sounds<'a>(
    lib: &'a PrivateSoundLibrary,
    tab: SoundboardPopoutTab,
    category: &str,
    query: &str,
    hotkey_label: impl Fn(&HotkeyCombo) -> String,
) -> Vec<&'a PrivateSoundEntry> {
    if matches!(
        tab,
        SoundboardPopoutTab::ServerSounds | SoundboardPopoutTab::Online
    ) {
        return Vec::new();
    }
    let cat = category.trim();
    let filter_by_cat = !cat.is_empty() && !cat.eq_ignore_ascii_case("All");
    let q = query.trim().to_ascii_lowercase();

    lib.sounds
        .iter()
        .filter(|entry| {
            if matches!(tab, SoundboardPopoutTab::Favorites) && !entry.favorite {
                return false;
            }
            if filter_by_cat && !entry.category.eq_ignore_ascii_case(cat) {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            if entry.name.to_ascii_lowercase().contains(&q)
                || entry.category.to_ascii_lowercase().contains(&q)
                || entry
                    .emoji
                    .as_deref()
                    .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
            {
                return true;
            }
            entry
                .hotkey
                .as_ref()
                .is_some_and(|hk| hotkey_label(hk).to_ascii_lowercase().contains(&q))
        })
        .collect()
}

/// Props passed to [`render_unified_soundboard_popout`].
pub struct UnifiedPopoutProps<'a> {
    pub lib: &'a PrivateSoundLibrary,
    pub snapshot: &'a SoundboardPlaybackSnapshot,
    pub active_tab: SoundboardPopoutTab,
    pub selected_category: &'a str,
    pub query: &'a str,
    pub search_editor: Entity<Editor>,
    pub adding_category: bool,
    pub new_category_editor: Option<Entity<Editor>>,
    pub renaming_category: Option<&'a str>,
    pub rename_category_editor: Option<Entity<Editor>>,
    pub call_sounds_expanded: bool,
    pub friend_sounds_expanded: bool,
    pub call_event_loading: [bool; 2],
    pub call_event_error: [&'a Option<String>; 2],
    pub mic_recording: bool,
    pub scroll: ScrollHandle,
    pub bounds_map: SliderBoundsMap,
    pub in_call: bool,
    pub mic_muted: bool,
    pub online_tab_content: Option<AnyElement>,
    pub server_favorites_section: Option<AnyElement>,
    pub server_sounds_content: Option<AnyElement>,
}

/// Renders one evenly balanced full-width tab button in the popout header.
fn render_tab_button<V: 'static>(
    id: &'static str,
    label: impl Into<SharedString>,
    badge: Option<usize>,
    active: bool,
    on_click: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .px(px(6.))
        .py(px(6.))
        .rounded(px(7.))
        .cursor_pointer()
        .bg(if active {
            rgba(0x5865_F2FF)
        } else {
            rgba(0x0000_0000)
        })
        .hover(move |style| {
            style.bg(if active {
                rgba(0x5865_F2FF)
            } else {
                color("--interactive-background-hover")
            })
        })
        .text_size(px(12.))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            gpui::white()
        } else {
            color("--text-default").into()
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            on_click(this, window, cx);
        }))
        .child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label.into()),
        )
        .when_some(badge, |this, count| {
            this.child(
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(8.))
                    .flex_shrink_0()
                    .bg(if active {
                        rgba(0xFFFF_FF33)
                    } else {
                        color("--background-mod-strong")
                    })
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(if active {
                        gpui::white()
                    } else {
                        color("--text-muted").into()
                    })
                    .child(count.to_string()),
            )
        })
        .into_any_element()
}

/// Renders the unified Soundboard Studio popout (generic over host view `V`).
pub(in crate::ui) fn render_unified_soundboard_popout<V: 'static>(
    props: UnifiedPopoutProps<'_>,
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let UnifiedPopoutProps {
        lib,
        snapshot,
        active_tab,
        selected_category,
        query,
        search_editor,
        adding_category,
        new_category_editor,
        renaming_category,
        rename_category_editor,
        call_sounds_expanded,
        call_event_loading,
        call_event_error,
        mic_recording,
        scroll,
        bounds_map,
        in_call,
        mic_muted,
        online_tab_content,
        server_favorites_section,
        server_sounds_content,
        friend_sounds_expanded,
    } = props;

    let friend_overrides_list: Vec<(u64, String, crate::soundboard::contract::FriendCallEventSounds)> =
        lib.call_event_sounds
            .friend_overrides
            .iter()
            .filter_map(|(uid_str, entry)| {
                let uid = uid_str.parse::<u64>().ok()?;
                let name = if entry.display_name.trim().is_empty() {
                    format!("User {uid}")
                } else {
                    entry.display_name.clone()
                };
                Some((uid, name, entry.clone()))
            })
            .collect();
    let friend_sounds_count = friend_overrides_list.len();

    let total_count = lib.sounds.len();
    let categories = all_categories(lib);
    let filtered = filter_private_sounds(lib, active_tab, selected_category, query, format_hotkey);

    // Top 4 evenly balanced segmented tabs in ONE crisp row.
    let on_tab_my = on_action.clone();
    let on_tab_online = on_action.clone();
    let on_tab_fav = on_action.clone();
    let on_tab_srv = on_action.clone();
    let header_tabs = div()
        .flex()
        .flex_row()
        .flex_none()
        .w_full()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .px(px(12.))
        .pt(px(10.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .p(px(4.))
                .rounded(px(9.))
                .bg(color("--background-base-lowest"))
                .border_1()
                .border_color(color("--border-subtle"))
                .child(render_tab_button(
                    "psb-tab-my",
                    "My Sounds",
                    Some(total_count),
                    active_tab == SoundboardPopoutTab::MySounds,
                    move |this, window, cx| {
                        on_tab_my(
                            this,
                            SoundboardUiAction::SelectTab(SoundboardPopoutTab::MySounds),
                            window,
                            cx,
                        );
                    },
                    cx,
                ))
                .child(render_tab_button(
                    "psb-tab-online",
                    "Online",
                    None,
                    active_tab == SoundboardPopoutTab::Online,
                    move |this, window, cx| {
                        on_tab_online(
                            this,
                            SoundboardUiAction::SelectTab(SoundboardPopoutTab::Online),
                            window,
                            cx,
                        );
                    },
                    cx,
                ))
                .child(render_tab_button(
                    "psb-tab-fav",
                    "★ Favorites",
                    None,
                    active_tab == SoundboardPopoutTab::Favorites,
                    move |this, window, cx| {
                        on_tab_fav(
                            this,
                            SoundboardUiAction::SelectTab(SoundboardPopoutTab::Favorites),
                            window,
                            cx,
                        );
                    },
                    cx,
                ))
                .child(render_tab_button(
                    "psb-tab-server",
                    "Server",
                    None,
                    active_tab == SoundboardPopoutTab::ServerSounds,
                    move |this, window, cx| {
                        on_tab_srv(
                            this,
                            SoundboardUiAction::SelectTab(SoundboardPopoutTab::ServerSounds),
                            window,
                            cx,
                        );
                    },
                    cx,
                )),
        );

    // Main body content changes seamlessly based on active tab.
    let body: AnyElement = if active_tab == SoundboardPopoutTab::Online {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .max_w_full()
            .min_h_0()
            .overflow_hidden()
            .child(online_tab_content.unwrap_or_else(|| {
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(color("--text-muted"))
                    .child("Online soundboard unavailable.")
                    .into_any_element()
            }))
            .into_any_element()
    } else if active_tab == SoundboardPopoutTab::ServerSounds {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .max_w_full()
            .min_h_0()
            .overflow_hidden()
            .child(server_sounds_content.unwrap_or_else(|| {
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(color("--text-muted"))
                    .child("No server sounds loaded yet.")
                    .into_any_element()
            }))
            .into_any_element()
    } else {
        let on_add = on_action.clone();
        let on_clear_search = on_action.clone();

        let is_favorites = active_tab == SoundboardPopoutTab::Favorites;
        let has_server_favorites = server_favorites_section.is_some();

        // Categories to show: on Favorites, only categories that actually have favorited sounds.
        let visible_categories: Vec<String> = if is_favorites {
            let mut fav_cats = vec!["All".to_owned()];
            for sound in &lib.sounds {
                if sound.favorite {
                    let clean = sound.category.trim();
                    if !clean.is_empty()
                        && !fav_cats
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(clean))
                    {
                        fav_cats.push(clean.to_owned());
                    }
                }
            }
            if fav_cats.len() == 1 {
                Vec::new()
            } else {
                fav_cats
            }
        } else {
            categories
        };
        let has_any_favorites = lib.sounds.iter().any(|s| s.favorite);
        let show_cat_row = if is_favorites {
            has_any_favorites && !visible_categories.is_empty()
        } else {
            true
        };

        // Clean roomy toolbar row: sleek search bar (flex_1) + [+ Add] (My Sounds only).
        let toolbar = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .w_full()
            .min_w_0()
            .max_w_full()
            .overflow_hidden()
            .px(px(12.))
            .pt(px(10.))
            .when(!show_cat_row, |this| this.pb(px(8.)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .flex_1()
                    .min_w_0()
                    .h(px(34.))
                    .px(px(10.))
                    .overflow_hidden()
                    .rounded(px(9.))
                    .bg(color("--background-base-lowest"))
                    .border_1()
                    .border_color(rgba(0xFFFF_FF14))
                    .child(div().flex().items_center().flex_shrink_0().child(icon(
                        "picker_search",
                        15.,
                        "--text-muted",
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(search_editor),
                    )
                    .when(!query.is_empty(), |this| {
                        this.child(
                            div()
                                .id("psb-search-clear")
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(22.))
                                .h(px(22.))
                                .rounded(px(5.))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(color("--text-muted"))
                                .hover(|style| {
                                    style
                                        .bg(color("--interactive-background-hover"))
                                        .text_color(color("--text-strong"))
                                })
                                .tooltip(|_, cx| cx.new(|_| ActionTooltip("Clear search")).into())
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_clear_search(
                                        this,
                                        SoundboardUiAction::ClearPrivateSearch,
                                        window,
                                        cx,
                                    );
                                }))
                                .child("×"),
                        )
                    }),
            )
            .when(!is_favorites, |this| {
                let on_clean = on_action.clone();
                let on_record = on_action.clone();
                let on_export_pack = on_action.clone();
    let on_import_pack = on_action.clone();
    let export_cat = selected_category.to_owned();
    let on_share_pack = on_action.clone();
                let has_shareable_cat = {
                    let c = selected_category.trim();
                    !c.is_empty() && !c.eq_ignore_ascii_case("All")
                };
                let share_cat = selected_category.to_owned();
                this.child(
                    div()
                        .id("psb-record-mic")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(34.))
                        .h(px(34.))
                        .rounded(px(9.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .bg(if mic_recording {
                            rgba(0xED42_4538)
                        } else {
                            color("--background-mod-subtle")
                        })
                        .border_1()
                        .border_color(if mic_recording {
                            rgba(0xED42_45EE)
                        } else {
                            rgba(0xED42_4555)
                        })
                        .hover(|style| style.bg(rgba(0xED42_4540)))
                        .tooltip(move |_, cx| {
                            let msg = if mic_recording {
                                "Stop mic recording"
                            } else {
                                "Record microphone clip"
                            };
                            cx.new(|_| ActionTooltip(msg)).into()
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_record(this, SoundboardUiAction::ToggleMicRecord, window, cx);
                        }))
                        .child(
                            div()
                                .size(px(10.))
                                .rounded(px(if mic_recording { 2. } else { 5. }))
                                .bg(rgba(0xED42_45FF)),
                        ),
                )
                .when(has_shareable_cat, |this| {
                    this.child(
                        div()
                            .id("psb-share-pack")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(34.))
                            .h(px(34.))
                            .rounded(px(9.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .bg(color("--background-mod-subtle"))
                            .border_1()
                            .border_color(rgba(0x5865_F255))
                            .hover(|style| style.bg(rgba(0x5865_F226)))
                            .tooltip(|_, cx| {
                                cx.new(|_| ActionTooltip("Share Category Pack")).into()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_share_pack(
                                    this,
                                    SoundboardUiAction::ShareCategoryPack(share_cat.clone()),
                                    window,
                                    cx,
                                );
                            }))
                            .child(div().text_size(px(13.)).child("📦")),
                    )
                })
                .child(
                    div()
                        .id("psb-export-pack")
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(px(34.))
                        .px(px(8.))
                        .rounded(px(9.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .bg(color("--background-mod-subtle"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .hover(|style| style.bg(color("--interactive-background-hover")))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color("--text-default"))
                        .tooltip(|_, cx| {
                            cx.new(|_| ActionTooltip("Export Pack (.gcpack)")).into()
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_export_pack(
                                this,
                                SoundboardUiAction::ExportCategoryPack(export_cat.clone()),
                                window,
                                cx,
                            );
                        }))
                        .child("Export"),
                )
                .child(
                    div()
                        .id("psb-import-pack")
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(px(34.))
                        .px(px(8.))
                        .rounded(px(9.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .bg(color("--background-mod-subtle"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .hover(|style| style.bg(color("--interactive-background-hover")))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color("--text-default"))
                        .tooltip(|_, cx| {
                            cx.new(|_| ActionTooltip("Import Pack (.gcpack)")).into()
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_import_pack(this, SoundboardUiAction::ImportPackDialog, window, cx);
                        }))
                        .child("Pack+"),
                )
                .child(
                    div()
                        .id("psb-add-btn")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(px(9.))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .bg(rgba(0x5865_F2FF))
                        .hover(|style| style.bg(rgba(0x4752_C4FF)))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(gpui::white())
                        .tooltip(|_, cx| cx.new(|_| ActionTooltip("Import audio files")).into())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_add(this, SoundboardUiAction::OpenImportDialog, window, cx);
                        }))
                        .child(icon("sb_plus", 13., "--white"))
                        .child("Import"),
                )
                .child(
                    div()
                        .id("psb-clean-orphans")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(34.))
                        .h(px(34.))
                        .rounded(px(9.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .bg(color("--background-mod-subtle"))
                        .border_1()
                        .border_color(rgba(0xFFFF_FF14))
                        .hover(|style| style.bg(color("--interactive-background-hover")))
                        .tooltip(|_, cx| cx.new(|_| ActionTooltip("Clean orphan files")).into())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_clean(this, SoundboardUiAction::CleanOrphans, window, cx);
                        }))
                        .child(icon("search_trash", 15., "--text-default")),
                )
            });

        // Category filter pill row wrapping cleanly with zero mid-button clipping.
        let cat_row = show_cat_row.then(|| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .px(px(12.))
                .pt(px(8.))
                .pb(px(8.))
                .children(visible_categories.into_iter().map(|cat| {
                    let is_selected = selected_category.eq_ignore_ascii_case(&cat);
                    let is_custom = !is_favorites && !is_builtin_category(&cat);
                    let is_renaming =
                        is_custom && renaming_category.is_some_and(|r| r.eq_ignore_ascii_case(&cat));
                    if is_renaming && let Some(editor) = rename_category_editor.clone() {
                        let on_save = on_action.clone();
                        let on_cancel = on_action.clone();
                        let old_name = cat.clone();
                        let save_editor = editor.clone();
                        return div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .h(px(24.))
                            .px(px(6.))
                            .rounded(px(12.))
                            .bg(color("--background-base-lowest"))
                            .border_1()
                            .border_color(rgba(0x5865_F2AA))
                            .child(div().w(px(92.)).child(editor))
                            .child(
                                div()
                                    .id(SharedString::from(format!("psb-cat-ren-ok-{cat}")))
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .bg(rgba(0x5865_F2FF))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(gpui::white())
                                    .tooltip(|_, cx| {
                                        cx.new(|_| ActionTooltip("Save category name")).into()
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let new_name = save_editor.read(cx).text().trim().to_owned();
                                        on_save(
                                            this,
                                            SoundboardUiAction::RenameCategory {
                                                old_name: old_name.clone(),
                                                new_name,
                                            },
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child("✓"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("psb-cat-ren-cancel-{cat}")))
                                    .px(px(4.))
                                    .py(px(1.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(color("--text-muted"))
                                    .hover(|s| s.text_color(color("--text-strong")))
                                    .tooltip(|_, cx| {
                                        cx.new(|_| ActionTooltip("Cancel rename")).into()
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_cancel(
                                            this,
                                            SoundboardUiAction::CancelRenameCategory,
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child("×"),
                            )
                            .into_any_element();
                    }

                    let on_cat_click = on_action.clone();
                    let cat_value = cat.clone();
                    if is_custom {
                        let grp = SharedString::from(format!("psb-cat-grp-{cat}"));
                        let on_rename = on_action.clone();
                        let cat_for_rename = cat.clone();
                        let on_del = on_action.clone();
                        let cat_for_del = cat.clone();
                        div()
                            .id(SharedString::from(format!("psb-cat-{cat}")))
                            .group(grp.clone())
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .pl(px(10.))
                            .pr(px(5.))
                            .py(px(4.))
                            .rounded(px(12.))
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(if is_selected {
                                rgba(0x5865_F2FF)
                            } else {
                                rgba(0xFFFF_FF12)
                            })
                            .bg(if is_selected {
                                rgba(0x5865_F2FF)
                            } else {
                                color("--background-mod-subtle")
                            })
                            .hover(move |style| {
                                style.bg(if is_selected {
                                    rgba(0x4752_C4FF)
                                } else {
                                    color("--interactive-background-hover")
                                })
                            })
                            .text_size(px(11.))
                            .font_weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_selected {
                                gpui::white()
                            } else {
                                color("--text-default").into()
                            })
                            .tooltip(|_, cx| {
                                cx.new(|_| ActionTooltip("Right-click to rename category"))
                                    .into()
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_rename(
                                        this,
                                        SoundboardUiAction::StartRenameCategory(
                                            cat_for_rename.clone(),
                                        ),
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_cat_click(
                                    this,
                                    SoundboardUiAction::SelectCategory(cat_value.clone()),
                                    window,
                                    cx,
                                );
                            }))
                            .child(cat.clone())
                            .child(
                                div()
                                    .id(SharedString::from(format!("psb-cat-del-{cat}")))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(16.))
                                    .h(px(16.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if is_selected {
                                        rgba(0xFFFF_FFCC)
                                    } else {
                                        rgba(0xB5BA_C1CC)
                                    })
                                    .opacity(if is_selected { 0.55 } else { 0.0 })
                                    .group_hover(grp, |s| s.opacity(1.0))
                                    .hover(|s| {
                                        s.bg(rgba(0xED42_4588)).text_color(gpui::white())
                                    })
                                    .tooltip(|_, cx| {
                                        cx.new(|_| {
                                            ActionTooltip(
                                                "Remove category (keeps sounds in Memes)",
                                            )
                                        })
                                        .into()
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        on_del(
                                            this,
                                            SoundboardUiAction::DeleteCategory(
                                                cat_for_del.clone(),
                                            ),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child("×"),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .id(SharedString::from(format!("psb-cat-{cat}")))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(12.))
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(if is_selected {
                                rgba(0x5865_F2FF)
                            } else {
                                rgba(0xFFFF_FF12)
                            })
                            .bg(if is_selected {
                                rgba(0x5865_F2FF)
                            } else {
                                color("--background-mod-subtle")
                            })
                            .hover(move |style| {
                                style.bg(if is_selected {
                                    rgba(0x4752_C4FF)
                                } else {
                                    color("--interactive-background-hover")
                                })
                            })
                            .text_size(px(11.))
                            .font_weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_selected {
                                gpui::white()
                            } else {
                                color("--text-default").into()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_cat_click(
                                    this,
                                    SoundboardUiAction::SelectCategory(cat_value.clone()),
                                    window,
                                    cx,
                                );
                            }))
                            .child(cat)
                            .into_any_element()
                    }
                }))
                .when(!is_favorites && !adding_category, |this| {
                    let on_start_add = on_action.clone();
                    this.child(
                        div()
                            .id("psb-cat-new")
                            .px(px(9.))
                            .py(px(4.))
                            .rounded(px(12.))
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .border_1()
                            .border_color(rgba(0xFFFF_FF12))
                            .bg(color("--background-mod-subtle"))
                            .hover(|style| style.bg(color("--interactive-background-hover")))
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(color("--text-muted"))
                            .tooltip(|_, cx| cx.new(|_| ActionTooltip("New category")).into())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_start_add(
                                    this,
                                    SoundboardUiAction::StartAddCategory,
                                    window,
                                    cx,
                                );
                            }))
                            .child("+"),
                    )
                })
                .when(!is_favorites && adding_category, |this| {
                    if let Some(editor) = new_category_editor.clone() {
                        let on_cat_add = on_action.clone();
                        let on_cat_cancel = on_action.clone();
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.))
                                .h(px(24.))
                                .px(px(6.))
                                .rounded(px(12.))
                                .bg(color("--background-base-lowest"))
                                .border_1()
                                .border_color(rgba(0x5865_F2AA))
                                .child(div().w(px(96.)).child(editor.clone()))
                                .child(
                                    div()
                                        .id("psb-cat-confirm")
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(8.))
                                        .cursor_pointer()
                                        .whitespace_nowrap()
                                        .bg(rgba(0x5865_F2FF))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(gpui::white())
                                        .tooltip(|_, cx| {
                                            cx.new(|_| ActionTooltip("Add category")).into()
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let name = editor.read(cx).text().trim().to_owned();
                                            if !name.is_empty() {
                                                on_cat_add(
                                                    this,
                                                    SoundboardUiAction::AddCategory(name),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        }))
                                        .child("Add"),
                                )
                                .child(
                                    div()
                                        .id("psb-cat-cancel")
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(8.))
                                        .cursor_pointer()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(color("--text-muted"))
                                        .hover(|s| s.text_color(color("--text-strong")))
                                        .tooltip(|_, cx| {
                                            cx.new(|_| ActionTooltip("Cancel")).into()
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_cat_cancel(
                                                this,
                                                SoundboardUiAction::CancelAddCategory,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("×"),
                                ),
                        )
                    } else {
                        this
                    }
                })
        });

        // 3-column responsive grid of sound tiles (or streamlined empty state).
        let grid_or_empty: AnyElement =
            if filtered.is_empty() && is_favorites && has_server_favorites {
                div()
                    .w_full()
                    .px(px(2.))
                    .pb(px(2.))
                    .text_size(px(11.5))
                    .text_color(color("--text-muted"))
                    .child("Star sounds in My Sounds to pin them here too.")
                    .into_any_element()
            } else if filtered.is_empty() {
                let show_browse_online =
                    active_tab == SoundboardPopoutTab::MySounds && query.trim().is_empty();
                let show_fav_quick_actions = is_favorites;
                let empty_title = if is_favorites {
                    "No favorite sounds yet"
                } else if !query.trim().is_empty() {
                    "No matching sounds"
                } else {
                    "Drop MP3, WAV, OGG, FLAC here or click + Import"
                };
                let empty_sub = if is_favorites {
                    "Star any sound in My Sounds to pin it here."
                } else if !query.trim().is_empty() {
                    "Try a different search term or clear the filter."
                } else {
                    "Also supports OPUS, M4A, AAC, and WebM."
                };
                let on_browse_online = on_action.clone();
                let on_fav_online = on_action.clone();
                let on_fav_my = on_action.clone();
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .w_full()
                    .py(px(44.))
                    .px(px(20.))
                    .rounded(px(12.))
                    .border_1()
                    .border_dashed()
                    .border_color(color("--border-subtle"))
                    .bg(color("--background-base-low"))
                    .child(icon("voice_soundboard", 28., "--text-muted"))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color("--text-strong"))
                            .child(empty_title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(color("--text-muted"))
                            .child(empty_sub),
                    )
                    .when(show_browse_online, |this| {
                        this.child(
                            div()
                                .id("psb-empty-browse-online")
                                .mt(px(4.))
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(px(7.))
                                .cursor_pointer()
                                .bg(color("--background-mod-subtle"))
                                .border_1()
                                .border_color(color("--border-subtle"))
                                .hover(|style| style.bg(color("--interactive-background-hover")))
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color("--text-strong"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_browse_online(
                                        this,
                                        SoundboardUiAction::SelectTab(SoundboardPopoutTab::Online),
                                        window,
                                        cx,
                                    );
                                }))
                                .child("Browse Online Sounds →"),
                        )
                    })
                    .when(show_fav_quick_actions, |this| {
                        this.child(
                            div()
                                .mt(px(6.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .id("psb-fav-browse-online")
                                        .px(px(12.))
                                        .py(px(6.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .bg(rgba(0x5865_F2FF))
                                        .hover(|style| style.bg(rgba(0x4752_C4FF)))
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_fav_online(
                                                this,
                                                SoundboardUiAction::SelectTab(
                                                    SoundboardPopoutTab::Online,
                                                ),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("Browse Online"),
                                )
                                .child(
                                    div()
                                        .id("psb-fav-go-my")
                                        .px(px(12.))
                                        .py(px(6.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .bg(color("--background-mod-subtle"))
                                        .border_1()
                                        .border_color(rgba(0xFFFF_FF14))
                                        .hover(|style| {
                                            style.bg(color("--interactive-background-hover"))
                                        })
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(color("--text-strong"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_fav_my(
                                                this,
                                                SoundboardUiAction::SelectTab(
                                                    SoundboardPopoutTab::MySounds,
                                                ),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("Go to My Sounds"),
                                ),
                        )
                    })
                    .into_any_element()
            } else {
                let mut rows = div().flex().flex_col().gap(px(8.)).w_full();
                for chunk in filtered.chunks(3) {
                    let mut row = div().flex().flex_row().gap(px(8.)).w_full();
                    for entry in chunk {
                        let hk_label = entry.hotkey.as_ref().map(format_hotkey);
                        let call_badges = lib
                            .call_event_sounds
                            .badges_for_private(&entry.id, entry.source_fingerprint.as_deref());
                        row = row.child(div().flex_1().min_w_0().child(render_sound_tile(
                            entry,
                            snapshot,
                            in_call,
                            hk_label.as_deref(),
                            call_badges,
                            on_action.clone(),
                            cx,
                        )));
                    }
                    // Fill trailing columns so cards keep exact 1/3 studio width.
                    for _ in chunk.len()..3 {
                        row = row.child(div().flex_1().min_w_0());
                    }
                    rows = rows.child(row);
                }
                rows.into_any_element()
            };

        let scroll_body = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .border_t_1()
            .border_color(color("--border-subtle"))
            .child(
                div()
                    .id("psb-grid-scroll")
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w_full()
                            .pl(px(12.))
                            .pr(px(20.))
                            .pt(px(10.))
                            .pb(px(14.))
                            .gap(px(10.))
                            .child(grid_or_empty)
                            .when(is_favorites, |this| {
                                this.when_some(server_favorites_section, |this, section| {
                                    this.child(
                                        div()
                                            .pt(px(6.))
                                            .border_t_1()
                                            .border_color(color("--border-subtle"))
                                            .child(section),
                                    )
                                })
                            }),
                    ),
            )
            .child(crate::ui::settings::auto_scrollbar(scroll));

        // Sleek collapsible CALL SOUNDS strip inside My Sounds only.
        let call_sounds_strip = (!is_favorites).then(|| {
            let call_events = &lib.call_event_sounds;
            let render_summary_chip = |slot_kind: CallEventSlotKind, cx: &mut Context<V>| -> AnyElement {
                let idx = slot_kind.index();
                let cfg = call_events.slot(slot_kind);
                let assigned = cfg.is_assigned();
                let enabled = cfg.enabled && assigned;
                let loading_slot = call_event_loading[idx];
                let error_slot = call_event_error[idx].clone();
                let name = if loading_slot {
                    "Loading…".to_owned()
                } else if assigned {
                    if cfg.title.trim().is_empty() {
                        "Assigned".to_owned()
                    } else {
                        cfg.title.clone()
                    }
                } else {
                    "None".to_owned()
                };
                let tip: SharedString = if let Some(err) = error_slot {
                    err.into()
                } else if assigned {
                    format!("{}: {name}", slot_kind.label()).into()
                } else {
                    format!("No {} sound assigned", slot_kind.label()).into()
                };
                let dot_color = if !enabled {
                    color("--text-muted")
                } else if slot_kind == CallEventSlotKind::Join {
                    rgba(0x57F2_87FF).into()
                } else {
                    rgba(0xED42_45FF).into()
                };
                let on_prev = on_action.clone();
                let on_clear = on_action.clone();
                let short_tag = if slot_kind == CallEventSlotKind::Join {
                    "Join:"
                } else {
                    "Leave:"
                };
                let prev_tip = if slot_kind == CallEventSlotKind::Join {
                    "Preview Join Sound"
                } else {
                    "Preview Leave Sound"
                };
                let clear_tip = if slot_kind == CallEventSlotKind::Join {
                    "Clear Join Sound"
                } else {
                    "Clear Leave Sound"
                };
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .flex_1()
                    .min_w_0()
                    .h(px(20.))
                    .px(px(5.))
                    .rounded(px(5.))
                    .bg(rgba(0xFFFF_FF08))
                    .child(
                        div()
                            .w(px(6.))
                            .h(px(6.))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(dot_color),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color("--text-muted"))
                            .child(short_tag),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "psb-ce-sum-{}",
                                slot_kind.key()
                            )))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(10.))
                            .text_color(if assigned {
                                color("--text-default")
                            } else {
                                color("--text-muted")
                            })
                            .tooltip(move |_, cx| cx.new(|_| DynamicTooltip(tip.clone())).into())
                            .child(name),
                    )
                    .when(assigned && !loading_slot, |this| {
                        this.child(
                            div()
                                .id(SharedString::from(format!(
                                    "psb-ce-sum-prev-{}",
                                    slot_kind.key()
                                )))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(18.))
                                .h(px(18.))
                                .rounded(px(4.))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .hover(|s| s.bg(color("--interactive-background-hover")))
                                .tooltip(move |_, cx| {
                                    cx.new(|_| ActionTooltip(prev_tip)).into()
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_prev(
                                        this,
                                        SoundboardUiAction::PreviewCallEvent { slot: slot_kind },
                                        window,
                                        cx,
                                    );
                                }))
                                .child(icon("headphones", 10.5, "--text-default")),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "psb-ce-sum-clear-{}",
                                    slot_kind.key()
                                )))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(16.))
                                .h(px(16.))
                                .rounded(px(4.))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_size(px(11.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(color("--text-muted"))
                                .hover(|s| s.bg(rgba(0xED42_4544)).text_color(gpui::white()))
                                .tooltip(move |_, cx| {
                                    cx.new(|_| ActionTooltip(clear_tip)).into()
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_clear(
                                        this,
                                        SoundboardUiAction::ClearCallEvent { slot: slot_kind },
                                        window,
                                        cx,
                                    );
                                }))
                                .child("×"),
                        )
                    })
                    .into_any_element()
            };

            let render_slot_row = |slot_kind: CallEventSlotKind, cx: &mut Context<V>| -> AnyElement {
                let idx = slot_kind.index();
                let cfg = call_events.slot(slot_kind);
                let assigned = cfg.is_assigned();
                let enabled = cfg.enabled && assigned;
                let loading_slot = call_event_loading[idx];
                let error_slot = call_event_error[idx].clone();
                let title_text = if loading_slot {
                    "Loading…".to_owned()
                } else if assigned {
                    if cfg.title.trim().is_empty() {
                        "Assigned sound".to_owned()
                    } else {
                        cfg.title.clone()
                    }
                } else {
                    "None".to_owned()
                };
                let title_tip: SharedString = if let Some(err) = &error_slot {
                    err.clone().into()
                } else if assigned {
                    title_text.clone().into()
                } else {
                    "Right-click a sound or use Online card icons to assign".into()
                };
                let on_toggle = on_action.clone();
                let on_prev = on_action.clone();
                let on_clear = on_action.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .min_w_0()
                    .h(px(24.))
                    .child(
                        div()
                            .w(px(64.))
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color("--text-default"))
                            .child(slot_kind.label()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "psb-ce-toggle-{}",
                                slot_kind.key()
                            )))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(8.))
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .bg(if enabled {
                                rgba(0x3BA5_5D44)
                            } else {
                                color("--background-mod-subtle")
                            })
                            .border_1()
                            .border_color(if enabled {
                                rgba(0x57F2_87AA)
                            } else {
                                rgba(0xFFFF_FF18)
                            })
                            .text_color(if enabled {
                                rgba(0x57F2_87FF)
                            } else if assigned {
                                color("--text-default")
                            } else {
                                color("--text-muted")
                            })
                            .when(assigned, |this| {
                                this.cursor_pointer()
                                    .hover(|s| s.bg(color("--interactive-background-hover")))
                                    .tooltip(|_, cx| {
                                        cx.new(|_| ActionTooltip("Toggle call event sound"))
                                            .into()
                                    })
                            })
                            .when(!assigned, |this| {
                                this.opacity(0.5).tooltip(|_, cx| {
                                    cx.new(|_| ActionTooltip("Assign a sound first")).into()
                                })
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if assigned {
                                    on_toggle(
                                        this,
                                        SoundboardUiAction::ToggleCallEvent { slot: slot_kind },
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .child(if enabled { "On" } else { "Off" }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "psb-ce-title-{}",
                                slot_kind.key()
                            )))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.))
                            .text_color(if error_slot.is_some() {
                                rgba(0xFF9E_9FFF).into()
                            } else if assigned {
                                color("--text-default")
                            } else {
                                color("--text-muted")
                            })
                            .tooltip(move |_, cx| {
                                cx.new(|_| DynamicTooltip(title_tip.clone())).into()
                            })
                            .child(title_text),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "psb-ce-prev-{}",
                                slot_kind.key()
                            )))
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .flex_shrink_0()
                            .bg(color("--background-mod-subtle"))
                            .border_1()
                            .border_color(rgba(0xFFFF_FF14))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if assigned && !loading_slot {
                                color("--text-default")
                            } else {
                                color("--text-muted")
                            })
                            .when(assigned && !loading_slot, |this| {
                                this.cursor_pointer()
                                    .hover(|s| s.bg(color("--interactive-background-hover")))
                            })
                            .when(!assigned || loading_slot, |this| this.opacity(0.45))
                            .tooltip(|_, cx| {
                                cx.new(|_| ActionTooltip("Preview locally (monitor only)")).into()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if assigned && !loading_slot {
                                    on_prev(
                                        this,
                                        SoundboardUiAction::PreviewCallEvent { slot: slot_kind },
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .child("Preview"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "psb-ce-clear-{}",
                                slot_kind.key()
                            )))
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .flex_shrink_0()
                            .bg(color("--background-mod-subtle"))
                            .border_1()
                            .border_color(rgba(0xFFFF_FF14))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if assigned {
                                color("--text-default")
                            } else {
                                color("--text-muted")
                            })
                            .when(assigned, |this| {
                                this.cursor_pointer().hover(|s| s.bg(rgba(0xED42_4538)))
                            })
                            .when(!assigned, |this| this.opacity(0.45))
                            .tooltip(|_, cx| {
                                cx.new(|_| ActionTooltip("Clear assigned call sound")).into()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if assigned {
                                    on_clear(
                                        this,
                                        SoundboardUiAction::ClearCallEvent { slot: slot_kind },
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .child("Clear"),
                    )
                    .into_any_element()
            };

            let on_toggle_strip = on_action.clone();
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .px(px(12.))
                .pb(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .rounded(px(8.))
                        .bg(color("--background-base-low"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .child(
                            div()
                                .id("psb-call-sounds-toggle")
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .w_full()
                                .min_w_0()
                                .h(px(28.))
                                .px(px(8.))
                                .cursor_pointer()
                                .hover(|s| s.bg(color("--interactive-background-hover")))
                                .tooltip(move |_, cx| {
                                    let msg = if call_sounds_expanded {
                                        "Collapse Call Sounds"
                                    } else {
                                        "Expand Call Sounds"
                                    };
                                    cx.new(|_| ActionTooltip(msg)).into()
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_toggle_strip(
                                        this,
                                        SoundboardUiAction::ToggleCallSoundsExpanded,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.))
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .text_size(px(10.))
                                                .text_color(color("--text-muted"))
                                                .child(if call_sounds_expanded {
                                                    "▾"
                                                } else {
                                                    "▸"
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(color("--text-muted"))
                                                .child("CALL SOUNDS"),
                                        ),
                                )
                                .child(render_summary_chip(CallEventSlotKind::Join, cx))
                                .child(render_summary_chip(CallEventSlotKind::Leave, cx)),
                        )
                        .when(call_sounds_expanded, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .w_full()
                                    .min_w_0()
                                    .px(px(8.))
                                    .py(px(6.))
                                    .border_t_1()
                                    .border_color(color("--border-subtle"))
                                    .child(render_slot_row(CallEventSlotKind::Join, cx))
                                    .child(render_slot_row(CallEventSlotKind::Leave, cx))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.))
                                            .pt(px(4.))
                                            .border_t_1()
                                            .border_color(color("--border-subtle"))
                                            .child(
                                                div()
                                                    .id("psb-friend-sounds-toggle")
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(5.))
                                                    .h(px(22.))
                                                    .px(px(4.))
                                                    .rounded(px(4.))
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(color("--interactive-background-hover"))
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            let on_action = on_action.clone();
                                                            on_action(
                                                                this,
                                                                SoundboardUiAction::ToggleFriendSoundsExpanded,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.))
                                                            .text_color(color("--text-muted"))
                                                            .child(if friend_sounds_expanded {
                                                                "▾"
                                                            } else {
                                                                "▸"
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(color("--text-subtle"))
                                                            .child(format!(
                                                                "Friend Sounds ({friend_sounds_count})"
                                                            )),
                                                    ),
                                            )
                                            .when(friend_sounds_expanded, |fc| {
                                                if friend_overrides_list.is_empty() {
                                                    fc.child(
                                                        div()
                                                            .px(px(6.))
                                                            .py(px(4.))
                                                            .text_size(px(11.))
                                                            .text_color(color("--text-muted"))
                                                            .child("Right-click a friend to assign a Join/Leave sound (local only)."),
                                                    )
                                                } else {
                                                    fc.children(
                                                        friend_overrides_list.into_iter().map(
                                                            |(uid, name, entry)| {
                                                                let on_prev_j = on_action.clone();
                                                                let on_prev_l = on_action.clone();
                                                                let on_del = on_action.clone();
                                                                let has_join =
                                                                    entry.join.is_assigned();
                                                                let has_leave =
                                                                    entry.leave.is_assigned();
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap(px(6.))
                                                                    .px(px(6.))
                                                                    .py(px(3.))
                                                                    .rounded(px(5.))
                                                                    .bg(color(
                                                                        "--background-mod-subtle",
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .text_size(px(11.))
                                                                            .font_weight(
                                                                                FontWeight::MEDIUM,
                                                                            )
                                                                            .text_color(color(
                                                                                "--text-default",
                                                                            ))
                                                                            .child(name),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex()
                                                                            .items_center()
                                                                            .gap(px(4.))
                                                                            .flex_none()
                                                                            .when(
                                                                                has_join,
                                                                                |r| {
                                                                                    r.child(
                                                                                        div()
                                                                                            .id(SharedString::from(format!("psb-fs-pj-{uid}")))
                                                                                            .px(px(5.))
                                                                                            .py(px(1.))
                                                                                            .rounded(px(4.))
                                                                                            .cursor_pointer()
                                                                                            .bg(color("--background-surface-high"))
                                                                                            .border_1()
                                                                                            .border_color(color("--border-subtle"))
                                                                                            .hover(|s| s.bg(color("--interactive-background-hover")))
                                                                                            .text_size(px(10.))
                                                                                            .text_color(color("--text-feedback-positive"))
                                                                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                                                                on_prev_j(
                                                                                                    this,
                                                                                                    SoundboardUiAction::PreviewFriendCallEvent {
                                                                                                        user_id: uid,
                                                                                                        slot: CallEventSlotKind::Join,
                                                                                                    },
                                                                                                    window,
                                                                                                    cx,
                                                                                                );
                                                                                            }))
                                                                                            .child("▶ J"),
                                                                                    )
                                                                                },
                                                                            )
                                                                            .when(
                                                                                has_leave,
                                                                                |r| {
                                                                                    r.child(
                                                                                        div()
                                                                                            .id(SharedString::from(format!("psb-fs-pl-{uid}")))
                                                                                            .px(px(5.))
                                                                                            .py(px(1.))
                                                                                            .rounded(px(4.))
                                                                                            .cursor_pointer()
                                                                                            .bg(color("--background-surface-high"))
                                                                                            .border_1()
                                                                                            .border_color(color("--border-subtle"))
                                                                                            .hover(|s| s.bg(color("--interactive-background-hover")))
                                                                                            .text_size(px(10.))
                                                                                            .text_color(color("--text-feedback-warning"))
                                                                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                                                                on_prev_l(
                                                                                                    this,
                                                                                                    SoundboardUiAction::PreviewFriendCallEvent {
                                                                                                        user_id: uid,
                                                                                                        slot: CallEventSlotKind::Leave,
                                                                                                    },
                                                                                                    window,
                                                                                                    cx,
                                                                                                );
                                                                                            }))
                                                                                            .child("▶ L"),
                                                                                    )
                                                                                },
                                                                            )
                                                                            .child(
                                                                                div()
                                                                                    .id(SharedString::from(format!("psb-fs-rm-{uid}")))
                                                                                    .px(px(4.))
                                                                                    .py(px(1.))
                                                                                    .rounded(px(4.))
                                                                                    .cursor_pointer()
                                                                                    .hover(|s| s.bg(color("--interactive-background-hover")))
                                                                                    .text_size(px(11.))
                                                                                    .text_color(color("--control-critical-secondary-text-default"))
                                                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                                                        on_del(
                                                                                            this,
                                                                                            SoundboardUiAction::ClearFriendCallEvent {
                                                                                                user_id: uid,
                                                                                                slot: None,
                                                                                            },
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    }))
                                                                                    .child("×"),
                                                                            ),
                                                                    )
                                                            },
                                                        ),
                                                    )
                                                }
                                            }),
                                    ),
                            )
                        }),
                )
        });

        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .max_w_full()
            .min_h_0()
            .overflow_hidden()
            .child(toolbar)
            .when_some(cat_row, |this, row| this.child(row))
            .when_some(call_sounds_strip, |this, strip| this.child(strip))
            .child(scroll_body)
            .into_any_element()
    };

    let on_drop_import = on_action.clone();

    div()
        .id("psb-unified-popout")
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .h_full()
        .min_w_0()
        .max_w_full()
        .rounded(px(12.))
        .overflow_hidden()
        .bg(color("--background-surface-high"))
        .border_1()
        .border_color(color("--border-subtle"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        // Full drag-and-drop overlay highlight for external audio files.
        .drag_over::<ExternalPaths>(|style, _, _, _| {
            style
                .border_2()
                .border_color(rgba(0x5865_F2FF))
                .bg(rgba(0x5865_F218))
        })
        .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
            let files = paths.paths().to_vec();
            if !files.is_empty() {
                on_drop_import(this, SoundboardUiAction::ImportFiles(files), window, cx);
            }
        }))
        .child(header_tabs)
        .child(body)
        .child(render_mixer_bar(
            lib, snapshot, in_call, mic_muted, bounds_map, on_action, cx,
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{all_categories, filter_private_sounds};
    use crate::soundboard::contract::{
        PrivateSoundEntry, PrivateSoundLibrary, SoundboardPopoutTab,
    };

    fn sample_lib() -> PrivateSoundLibrary {
        PrivateSoundLibrary {
            categories: vec!["Memes".into(), "Reactions".into(), "Clips".into()],
            sounds: vec![
                PrivateSoundEntry {
                    id: "1".into(),
                    name: "Airhorn".into(),
                    emoji: Some("🎺".into()),
                    category: "Memes".into(),
                    favorite: true,
                    hotkey: Some(vec![[0, 97, 0]]),
                    ..Default::default()
                },
                PrivateSoundEntry {
                    id: "2".into(),
                    name: "Vine Boom".into(),
                    emoji: Some("💥".into()),
                    category: "Reactions".into(),
                    favorite: false,
                    hotkey: Some(vec![[0, 98, 0]]),
                    ..Default::default()
                },
                PrivateSoundEntry {
                    id: "3".into(),
                    name: "Clutch".into(),
                    emoji: Some("🔥".into()),
                    category: "Custom".into(),
                    favorite: true,
                    hotkey: None,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn all_categories_prepends_all_and_deduplicates() {
        let mut lib = sample_lib();
        lib.categories.push("memes".into());
        lib.categories.push("All".into());
        let cats = all_categories(&lib);
        assert_eq!(cats, vec!["All", "Memes", "Reactions", "Clips", "Custom"]);
    }

    #[test]
    fn filter_by_tab_and_category() {
        let lib = sample_lib();
        let all = filter_private_sounds(&lib, SoundboardPopoutTab::MySounds, "All", "", |_| {
            String::new()
        });
        assert_eq!(all.len(), 3);

        let favs = filter_private_sounds(&lib, SoundboardPopoutTab::Favorites, "All", "", |_| {
            String::new()
        });
        assert_eq!(
            favs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["1", "3"]
        );

        let memes = filter_private_sounds(&lib, SoundboardPopoutTab::MySounds, "Memes", "", |_| {
            String::new()
        });
        assert_eq!(
            memes.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["1"]
        );

        let server =
            filter_private_sounds(&lib, SoundboardPopoutTab::ServerSounds, "All", "", |_| {
                String::new()
            });
        assert!(server.is_empty());

        let online = filter_private_sounds(&lib, SoundboardPopoutTab::Online, "All", "", |_| {
            String::new()
        });
        assert!(online.is_empty());
    }

    #[test]
    fn filter_matches_name_category_and_hotkey() {
        let lib = sample_lib();
        let label = |combo: &Vec<[u32; 3]>| match combo.first().map(|p| p[1]) {
            Some(97) => "Num 1".to_owned(),
            Some(98) => "Num 2".to_owned(),
            _ => String::new(),
        };

        let by_name =
            filter_private_sounds(&lib, SoundboardPopoutTab::MySounds, "All", "boom", label);
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].id, "2");

        let by_hk =
            filter_private_sounds(&lib, SoundboardPopoutTab::MySounds, "All", "num 1", label);
        assert_eq!(by_hk.len(), 1);
        assert_eq!(by_hk[0].id, "1");

        let by_cat =
            filter_private_sounds(&lib, SoundboardPopoutTab::MySounds, "All", "custom", label);
        assert_eq!(by_cat.len(), 1);
        assert_eq!(by_cat[0].id, "3");
    }
}
