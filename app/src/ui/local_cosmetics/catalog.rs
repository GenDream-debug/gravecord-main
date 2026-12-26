use super::{Id, Kind};
use crate::ui::profile_frames::{Frame, LayerKind, layer_url, parse_frame_item};
use dc_state::profile_effects::ProfileEffect;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub(in crate::ui) struct Card {
    pub kind: Kind,
    pub sku: Id,
    pub label: String,
    pub picture: String,
    pub asset: Option<String>,
    pub palette: Option<String>,
}

/// Returns true when `label` is missing or a raw/observed numeric fallback.
pub(in crate::ui) fn is_fallback_label(label: &str, sku: Id) -> bool {
    let trimmed = label.trim();
    trimmed.is_empty()
        || trimmed.starts_with("Observed ")
        || trimmed == sku.to_string()
        || trimmed.bytes().all(|b| b.is_ascii_digit())
}

/// Attempts to turn a human-readable URL/asset slug into Title Case,
/// ignoring pure hex hashes, `a_<hex>`/`v2_<hex>`, numeric IDs, and generic names.
fn readable_slug_from_hint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let last_seg = without_query.rsplit('/').next().unwrap_or(without_query);
    let stem = last_seg.split('.').next().unwrap_or(last_seg).trim();
    if stem.len() < 3 {
        return None;
    }
    let lower = stem.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "asset" | "static" | "thumbnail" | "preview" | "frame" | "effect" | "image" | "banner"
    ) {
        return None;
    }
    let core = lower
        .strip_prefix("a_")
        .or_else(|| lower.strip_prefix("v2_"))
        .unwrap_or(&lower);
    if core.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let words: Vec<String> = stem
        .split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .filter(|w| !w.bytes().all(|b| b.is_ascii_digit()))
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(&chars.as_str().to_ascii_lowercase());
                    out
                }
                None => String::new(),
            }
        })
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }
    Some(words.join(" "))
}

impl Card {
    pub(in crate::ui) fn is_observed_fallback(&self) -> bool {
        is_fallback_label(&self.label, self.sku)
    }

    pub(in crate::ui) fn display_label(&self) -> String {
        if !self.is_observed_fallback() {
            return self.label.clone();
        }
        if let Some(asset) = self.asset.as_deref()
            && let Some(slug) = readable_slug_from_hint(asset)
        {
            return slug;
        }
        if let Some(slug) = readable_slug_from_hint(&self.picture) {
            return slug;
        }
        let sku_str = self.sku.to_string();
        let short = if sku_str.len() > 4 {
            &sku_str[sku_str.len() - 4..]
        } else {
            &sku_str
        };
        let hint = match self.kind {
            Kind::Decoration => "Deco",
            Kind::Nameplate => "Nameplate",
            Kind::Effect => "Effect",
            Kind::Frame => "Frame",
        };
        format!("Observed Item #{short} · {hint}")
    }
}

pub(in crate::ui) fn is_allowed_cdn_url(url: &str) -> bool {
    url.starts_with("https://cdn.discordapp.com/")
        || url.starts_with("https://media.discordapp.net/")
}

/// Ordered, deduplicated preview URL fallback chain for an effect grid tile:
/// lightweight static thumbnails first (`card.picture` / `thumbnail_preview_src`
/// -> `reduced_motion_src` -> `static_frame_src`), falling back to `layers[0].src`.
pub(in crate::ui) fn effect_preview_urls(
    card: &Card,
    effect: Option<&ProfileEffect>,
) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let mut push = |url: &str| {
        if !url.is_empty() && is_allowed_cdn_url(url) && !urls.iter().any(|u| u == url) {
            urls.push(url.to_owned());
        }
    };
    push(&card.picture);
    if let Some(fx) = effect {
        push(&fx.thumbnail_preview_src);
        push(&fx.reduced_motion_src);
        if let Some(still) = fx.static_frame_src.as_deref() {
            push(still);
        }
        if let Some(layer) = fx.layers.first() {
            push(&layer.src);
        }
    }
    urls
}

#[derive(Default)]
pub(in crate::ui) struct Catalog {
    pub cards: Vec<Card>,
    counts: HashMap<i64, usize>,
    search: Option<(Kind, String, Vec<usize>)>,
    by_sku: HashMap<(i64, Id), usize>,
    by_asset: HashMap<(i64, String), usize>,
    pictures: HashMap<(i64, String), usize>,
    pub frames: HashMap<Id, Frame>,
    pub effects: HashMap<Id, ProfileEffect>,
}

fn sku(item: &Value) -> Option<Id> {
    ["sku_id", "skuId", "id"].iter().find_map(|k| {
        item[*k]
            .as_str()
            .and_then(|v| v.parse().ok())
            .or_else(|| item[*k].as_u64())
    })
}
pub(in crate::ui) fn art(id: Id, animated: bool) -> String {
    format!(
        "https://cdn.discordapp.com/media/v1/collectibles-shop/{id}/{}",
        if animated { "animated" } else { "static" }
    )
}

pub(super) fn next_page(offset: u32, body: &Value) -> Option<u32> {
    let count = u32::try_from(body["collections"].as_array()?.len()).ok()?;
    let next = offset.checked_add(count)?;
    (count != 0 && u64::from(next) < body["total"].as_u64()?).then_some(next)
}

fn kind(v: &Value) -> Option<Kind> {
    match (v["type"].as_i64(), v["type"].as_str()) {
        (Some(0), _) | (_, Some("avatar_decoration")) => Some(Kind::Decoration),
        (Some(1), _) | (_, Some("profile_effect")) => Some(Kind::Effect),
        (Some(2), _) | (_, Some("nameplate")) => Some(Kind::Nameplate),
        (Some(3), _) | (_, Some("profile_frame")) => Some(Kind::Frame),
        _ if v["effects"].is_array() || v["thumbnailPreviewSrc"].is_string() => Some(Kind::Effect),
        _ => None,
    }
}
impl Catalog {
    pub fn count(&self, kind: Kind) -> usize {
        self.counts
            .get(&kind.item_kind())
            .copied()
            .unwrap_or_default()
    }

    pub fn prepare_matching(&mut self, kind: Kind, query: &str) {
        if self
            .search
            .as_ref()
            .is_none_or(|(k, q, _)| *k != kind || q != query)
        {
            let mut hits: Vec<usize> = self
                .cards
                .iter()
                .enumerate()
                .filter_map(|(i, card)| {
                    (card.kind == kind
                        && (query.is_empty()
                            || card.label.to_lowercase().contains(query)
                            || card.display_label().to_lowercase().contains(query)
                            || card.sku.to_string().contains(query)))
                    .then_some(i)
                })
                .collect();
            hits.sort_by_key(|&i| self.cards[i].is_observed_fallback());
            self.search = Some((kind, query.to_owned(), hits));
        }
    }

    pub fn cached_matching(&self) -> impl Iterator<Item = &Card> {
        let cards = &self.cards;
        self.search
            .iter()
            .flat_map(|(_, _, hits)| hits)
            .filter_map(|&i| cards.get(i))
    }

    pub fn matching(&mut self, kind: Kind, query: &str) -> impl Iterator<Item = &Card> {
        self.prepare_matching(kind, query);
        self.cached_matching()
    }

    pub fn add(&mut self, mut card: Card) {
        card.asset = card
            .asset
            .take()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        card.picture = card.picture.trim().to_owned();
        if card.picture.is_empty() && card.asset.is_none() {
            return;
        }
        self.search = None;
        let kind_id = card.kind.item_kind();
        let sku_key = (kind_id, card.sku);
        let asset_key = card.asset.as_ref().map(|a| (kind_id, a.clone()));
        let pic_key = (!card.picture.is_empty()).then(|| (kind_id, card.picture.clone()));
        let index = self
            .by_sku
            .get(&sku_key)
            .or_else(|| asset_key.as_ref().and_then(|ak| self.by_asset.get(ak)))
            .or_else(|| pic_key.as_ref().and_then(|pk| self.pictures.get(pk)))
            .copied();
        let i = index.unwrap_or(self.cards.len());
        self.by_sku.insert(sku_key, i);
        if let Some(ak) = asset_key {
            self.by_asset.insert(ak, i);
        }
        if let Some(pk) = pic_key {
            self.pictures.insert(pk, i);
        }
        if let Some(existing_i) = index {
            let prev = &mut self.cards[existing_i];
            if is_fallback_label(&prev.label, prev.sku) && !is_fallback_label(&card.label, card.sku)
            {
                prev.label = card.label;
            }
            if prev.picture.is_empty() && !card.picture.is_empty() {
                prev.picture = card.picture;
            }
            if prev.palette.is_none() {
                prev.palette = card.palette;
            }
            if prev.asset.is_none() {
                prev.asset = card.asset;
            }
            return;
        }
        *self.counts.entry(kind_id).or_default() += 1;
        self.cards.push(card);
    }
    pub fn get(&self, kind: Kind, id: Id) -> Option<&Card> {
        self.cards.get(*self.by_sku.get(&(kind.item_kind(), id))?)
    }
    pub fn ingest(&mut self, v: &Value) {
        self.walk(v, &Value::Null, 0);
    }
    fn walk(&mut self, v: &Value, product: &Value, depth: usize) {
        if depth > 40 {
            return;
        }
        if let Some(list) = v.as_array() {
            for child in list {
                self.walk(child, product, depth + 1);
            }
            return;
        }
        if !v.is_object() {
            return;
        }
        // Storefront SKU types are unrelated to collectible types. Only the
        // nested item describes a decoration. Preserve each SKU of a variant group.
        let meta = &v["tenant_metadata"]["collectibles"];
        if meta["item"].is_object() {
            let mut item = meta["item"].clone();
            if item["type"].is_null() {
                item["type"] = meta["type"].clone();
            }
            if item["sku_id"].is_null()
                && let Some(id) = sku(v)
            {
                item["sku_id"] = id.to_string().into();
            }
            self.walk(&item, v, depth + 1);
        }
        if !v["skus"].is_array()
            && !v["tenant_metadata"].is_object()
            && !v["bundled_skus"].is_array()
            && !v["product"].is_object()
            && !v["items"].is_array()
            && !v["products"].is_array()
            && !v["categories"].is_array()
            && let Some(kind) = kind(v)
            && let Some(id) = sku(v).or_else(|| sku(product))
        {
            let bundled = product["bundled_products"].as_array().and_then(|list| {
                list.iter().find(|p| {
                    sku(p) == Some(id)
                        || p["items"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|i| sku(i) == Some(id)))
                })
            });
            fn non_empty(s: Option<&str>) -> Option<&str> {
                s.map(str::trim).filter(|t| !t.is_empty())
            }
            let name = bundled
                .and_then(|b| non_empty(b["name"].as_str()))
                .or_else(|| {
                    (product["bundled_products"]
                        .as_array()
                        .is_none_or(Vec::is_empty))
                    .then(|| {
                        non_empty(product["name"].as_str())
                            .or_else(|| non_empty(product["title"].as_str()))
                    })
                    .flatten()
                })
                .or_else(|| non_empty(v["title"].as_str()))
                .or_else(|| non_empty(v["name"].as_str()))
                .or_else(|| non_empty(v["label"].as_str()))
                .or_else(|| non_empty(v["product_name"].as_str()));
            let mut card = Card {
                kind,
                sku: id,
                label: name.map(str::to_owned).unwrap_or_else(|| id.to_string()),
                picture: String::new(),
                asset: v["asset"].as_str().map(str::to_owned),
                palette: v["palette"].as_str().map(str::to_owned),
            };
            match kind {
                Kind::Effect => {
                    let mut raw = v.clone();
                    raw["type"] = 1.into();
                    raw["sku_id"] = id.to_string().into();
                    if let Some(effect) = ProfileEffect::from_item(&raw) {
                        card.picture = [
                            Some(&effect.thumbnail_preview_src),
                            Some(&effect.reduced_motion_src),
                            effect.static_frame_src.as_ref(),
                            effect.layers.first().map(|l| &l.src),
                        ]
                        .into_iter()
                        .flatten()
                        .find(|s| !s.is_empty())
                        .cloned()
                        .unwrap_or_default();
                        if !effect.layers.is_empty()
                            || !effect.reduced_motion_src.is_empty()
                            || effect.static_frame_src.is_some()
                        {
                            self.effects.insert(id, effect);
                        }
                    }
                }
                Kind::Frame => {
                    if let Some(frame) = parse_frame_item(v)
                        && !frame.layers.is_empty()
                    {
                        let layer = frame
                            .layers
                            .iter()
                            .find(|l| {
                                !l.responsive
                                    && matches!(l.kind, LayerKind::Staple | LayerKind::Border)
                            })
                            .unwrap_or(&frame.layers[0]);
                        card.picture = layer_url(&frame.sku, &layer.id);
                        self.frames.insert(id, frame);
                    }
                }
                _ => card.picture = art(id, false),
            }
            let has_media = match kind {
                Kind::Frame => !card.picture.is_empty() && self.frames.contains_key(&id),
                Kind::Effect => !card.picture.is_empty() || self.effects.contains_key(&id),
                _ => {
                    !card.picture.is_empty()
                        || card.asset.as_deref().is_some_and(|a| !a.trim().is_empty())
                }
            };
            if has_media {
                self.add(card);
            }
        }
        for key in [
            "collections",
            "bundled_skus",
            "purchases",
            "collectibles_purchases",
            "product",
            "sku",
            "shop_blocks",
            "wishlist_items",
            "categories",
            "products",
            "items",
            "bundled_products",
            "variants",
            "profile_effects",
            "profile_effect_configs",
            "user_profile_effects",
            "userProfileEffects",
            "profileEffects",
            "sku_list",
            "skus",
        ] {
            if let Some(child) = v.get(key) {
                if let Some(variants) = child.as_object()
                    && matches!(key, "variants" | "purchases" | "collectibles_purchases")
                {
                    for variant in variants.values() {
                        self.walk(variant, v, depth + 1);
                    }
                } else {
                    self.walk(child, v, depth + 1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn catalog_search_invalidates_on_ingestion() {
        let mut catalog = Catalog::default();
        assert_eq!(catalog.matching(Kind::Decoration, "845").count(), 0);
        let item = json!({"sku_id":"845","type":0,"asset":"oak"});
        catalog.ingest(&item);
        catalog.ingest(&item);
        assert_eq!(catalog.count(Kind::Decoration), 1);
        assert_eq!(catalog.matching(Kind::Decoration, "845").count(), 1);
        assert_eq!(catalog.matching(Kind::Effect, "845").count(), 0);
    }

    #[test]
    fn storefront_variants_bundles_and_purchases() {
        let data = json!({"collections":[{"products":[{"id":"100","type":1,"skus":[
            {"id":"11","name":"Oak","tenant_metadata":{"collectibles":{"type":0,"item":{"asset":"a_oak"}}}},
            {"id":"12","bundled_skus":[{"id":"13","name":"Pine","tenant_metadata":{"collectibles":{"item":{"type":0,"asset":"a_pine"}}}}]}
        ]}]}],"total":3,"purchases":[{"product":{"name":"Old","items":[{"type":0,"sku_id":"14"}]}}]});
        let mut cat = Catalog::default();
        cat.ingest(&data);
        cat.ingest(&data);
        assert_eq!(cat.cards.len(), 3);
        assert_eq!(cat.get(Kind::Decoration, 13).unwrap().label, "Pine");
        assert_eq!(next_page(0, &data), Some(1));
        assert_eq!(next_page(2, &data), None);
        assert_eq!(next_page(0, &json!({"collections":[],"total":3})), None);
    }

    #[test]
    fn local_cosmetics_duplicate_picture_is_scoped_to_kind() {
        let mut cat = Catalog::default();
        cat.ingest(&json!({"items":[{"sku_id":"1","type":0,"asset":"a"},{"sku_id":"2","type":0,"asset":"a"},{"sku_id":"2","type":2,"asset":"a"}]}));
        assert_eq!(cat.cards.len(), 2);
    }

    #[test]
    fn local_cosmetics_bundled_frames_names_previews_and_duplicates() {
        let mut cat = Catalog::default();
        let data = json!({"categories":[{"products":[{"name":"bundle","bundled_products":[{"sku_id":"1","name":"Oak"},{"sku_id":"2","name":"Pine"}],
           "items":[{"sku_id":"1","type":3,"layers":[{"id":"side","type":"rail","responsive":true},{"id":"main","type":"border"}]},
                    {"sku_id":"2","type":"profile_frame","layers":[{"id":"lit","type":"staple"}]}],
           "variants":[{"items":[{"type":1,"sku_id":"3","thumbnailPreviewSrc":"thumb","effects":[{"src":"x","randomizedSources":[{"src":"y"}]}]}]}]}]}]});
        cat.ingest(&data);
        cat.ingest(&data);
        assert_eq!(cat.cards.len(), 3);
        assert_eq!(cat.cards[0].label, "Oak");
        assert_eq!(cat.cards[1].label, "Pine");
        assert!(cat.cards[0].picture.ends_with("/1/main/static"));
        assert_eq!(cat.cards[2].picture, "thumb");
        assert_eq!(cat.frames.len(), 2);
    }

    #[test]
    fn profile_effect_configs_and_preview_fallback_chain() {
        let mut cat = Catalog::default();
        let data = json!({
            "profile_effect_configs": [{
                "type": 1,
                "sku_id": "42",
                "title": "Test Effect",
                "thumbnailPreviewSrc": "https://cdn.discordapp.com/media/v1/collectibles-shop/thumb",
                "reducedMotionSrc": "https://cdn.discordapp.com/media/v1/collectibles-shop/reduced",
                "staticFrameSrc": "https://cdn.discordapp.com/media/v1/collectibles-shop/static",
                "effects": [
                    {"src": "https://cdn.discordapp.com/media/v1/collectibles-shop/layer0"},
                    {"src": "https://cdn.discordapp.com/media/v1/collectibles-shop/layer1"}
                ]
            }]
        });
        cat.ingest(&data);
        let card = cat.get(Kind::Effect, 42).expect("effect card ingested");
        let fx = cat.effects.get(&42).expect("effect config ingested");
        let urls = effect_preview_urls(card, Some(fx));
        assert_eq!(
            urls,
            vec![
                "https://cdn.discordapp.com/media/v1/collectibles-shop/thumb",
                "https://cdn.discordapp.com/media/v1/collectibles-shop/reduced",
                "https://cdn.discordapp.com/media/v1/collectibles-shop/static",
                "https://cdn.discordapp.com/media/v1/collectibles-shop/layer0",
            ]
        );
    }

    #[test]
    fn deduplicates_observed_by_asset_hash_and_upgrades_official_name() {
        let mut cat = Catalog::default();
        cat.add(Card {
            kind: Kind::Decoration,
            sku: 157961001,
            label: "Observed 157961001".to_owned(),
            picture: art(157961001, false),
            asset: Some("a_shared_hash".to_owned()),
            palette: None,
        });
        cat.add(Card {
            kind: Kind::Decoration,
            sku: 157961002,
            label: "Sakura Halo".to_owned(),
            picture: art(157961002, false),
            asset: Some("a_shared_hash".to_owned()),
            palette: None,
        });
        assert_eq!(cat.cards.len(), 1);
        assert_eq!(cat.count(Kind::Decoration), 1);
        assert_eq!(cat.cards[0].label, "Sakura Halo");
    }

    #[test]
    fn matching_sorts_named_catalog_items_ahead_of_observed_fallbacks() {
        let mut cat = Catalog::default();
        cat.add(Card {
            kind: Kind::Decoration,
            sku: 1579611234,
            label: "Observed 1579611234".to_owned(),
            picture: art(1579611234, false),
            asset: Some("a_obs".to_owned()),
            palette: None,
        });
        cat.add(Card {
            kind: Kind::Decoration,
            sku: 99,
            label: "Moonflowers".to_owned(),
            picture: art(99, false),
            asset: Some("a_moon".to_owned()),
            palette: None,
        });
        let labels: Vec<&str> = cat
            .matching(Kind::Decoration, "")
            .map(|c| c.label.as_str())
            .collect();
        assert_eq!(labels, vec!["Moonflowers", "Observed 1579611234"]);
    }

    #[test]
    fn skips_empty_preview_cards_and_formats_readable_fallback_labels() {
        let mut cat = Catalog::default();
        cat.add(Card {
            kind: Kind::Decoration,
            sku: 5555,
            label: "Observed 5555".to_owned(),
            picture: "   ".to_owned(),
            asset: Some("".to_owned()),
            palette: None,
        });
        assert!(cat.cards.is_empty());

        let obs = Card {
            kind: Kind::Decoration,
            sku: 1579619876,
            label: "Observed 1579619876".to_owned(),
            picture: art(1579619876, false),
            asset: None,
            palette: None,
        };
        assert!(obs.is_observed_fallback());
        assert_eq!(obs.display_label(), "Observed Item #9876 · Deco");

        let with_slug = Card {
            kind: Kind::Decoration,
            sku: 1579611111,
            label: "Observed 1579611111".to_owned(),
            picture: art(1579611111, false),
            asset: Some("neon_cat_ears.png".to_owned()),
            palette: None,
        };
        assert_eq!(with_slug.display_label(), "Neon Cat Ears");

        let with_hex = Card {
            kind: Kind::Nameplate,
            sku: 1579612222,
            label: "Observed 1579612222".to_owned(),
            picture: art(1579612222, false),
            asset: Some("a_deadbeef12345678".to_owned()),
            palette: None,
        };
        assert_eq!(with_hex.display_label(), "Observed Item #2222 · Nameplate");
    }
}
