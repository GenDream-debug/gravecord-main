//! Bounded self-contained Voice FX share codec (`gravecord-vfx:v1:<base64url-json>`).
//!
//! Strips local paths, private IDs, and hotkey bindings. Treats incoming chat tokens as
//! untrusted input and fails safely to `None` so invalid text renders normally.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dc_voice::voice_fx::{VOICE_FX_RECIPE_VERSION, VoiceFxMeta, VoiceFxParams, VoiceFxRecipe};
use serde::{Deserialize, Serialize};

pub const VOICE_FX_SHARE_PREFIX: &str = "gravecord-vfx:v1:";
/// Conservative cap leaving room for surrounding chat text under Discord's 2000-char limit.
pub const MAX_SHARE_TOKEN_LEN: usize = 1600;
const MAX_DECODED_JSON_BYTES: usize = 1500;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharedVoiceFx {
    pub v: u32,
    pub name: String,
    pub category: String,
    pub emoji: String,
    pub accent_color: String,
    pub params: VoiceFxParams,
}

impl SharedVoiceFx {
    pub fn from_recipe(recipe: &VoiceFxRecipe) -> Self {
        let clean = recipe.clone().sanitized();
        Self {
            v: VOICE_FX_RECIPE_VERSION,
            name: sanitize_label(&clean.meta.name, 48, "Custom Voice"),
            category: sanitize_label(&clean.meta.category, 32, "Custom"),
            emoji: sanitize_label(&clean.meta.emoji, 12, "🎛️"),
            accent_color: clean.meta.accent_color,
            params: clean.params,
        }
    }

    pub fn to_recipe(&self) -> VoiceFxRecipe {
        VoiceFxRecipe {
            schema_version: VOICE_FX_RECIPE_VERSION,
            meta: VoiceFxMeta {
                id: String::new(), // never leak or carry sender's private ID
                name: self.name.clone(),
                category: self.category.clone(),
                emoji: self.emoji.clone(),
                accent_color: self.accent_color.clone(),
                author: String::new(),
                tags: Vec::new(),
            },
            params: self.params.sanitized(),
        }
        .sanitized()
    }
}

fn sanitize_label(raw: &str, max_chars: usize, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Encodes a recipe as `gravecord-vfx:v1:<base64url-json>`, rejecting oversized outputs.
pub fn encode_voice_fx_share(recipe: &VoiceFxRecipe) -> Result<String, &'static str> {
    let payload = SharedVoiceFx::from_recipe(recipe);
    let json = serde_json::to_vec(&payload).map_err(|_| "failed to serialize recipe")?;
    if json.len() > MAX_DECODED_JSON_BYTES {
        return Err("voice recipe exceeds share size limit");
    }
    let encoded = URL_SAFE_NO_PAD.encode(json);
    let token = format!("{VOICE_FX_SHARE_PREFIX}{encoded}");
    if token.len() > MAX_SHARE_TOKEN_LEN {
        return Err("voice recipe share token exceeds message budget");
    }
    Ok(token)
}

/// Parses a `gravecord-vfx:v1:...` token from message text, returning `None` for any invalid,
/// oversized, unsupported-version, or malformed input.
pub fn parse_voice_fx_share(content: &str) -> Option<SharedVoiceFx> {
    let start = content.find(VOICE_FX_SHARE_PREFIX)?;
    let rest = &content[start + VOICE_FX_SHARE_PREFIX.len()..];
    let encoded_end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let encoded = &rest[..encoded_end];
    if encoded.is_empty() || VOICE_FX_SHARE_PREFIX.len() + encoded.len() > MAX_SHARE_TOKEN_LEN {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(encoded.as_bytes()).ok()?;
    if decoded.is_empty() || decoded.len() > MAX_DECODED_JSON_BYTES {
        return None;
    }
    let mut parsed: SharedVoiceFx = serde_json::from_slice(&decoded).ok()?;
    if parsed.v != VOICE_FX_RECIPE_VERSION {
        return None;
    }
    parsed.name = sanitize_label(&parsed.name, 48, "Custom Voice");
    parsed.category = sanitize_label(&parsed.category, 32, "Custom");
    parsed.emoji = sanitize_label(&parsed.emoji, 12, "🎛️");
    if !parsed.accent_color.starts_with('#')
        || parsed.accent_color.len() != 7
        || !parsed.accent_color[1..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        parsed.accent_color = "#34d399".to_owned();
    }
    parsed.params = parsed.params.sanitized();
    Some(parsed)
}

/// Removes a valid `gravecord-vfx:v1:...` token from message text so only the card displays it.
pub fn strip_voice_fx_share_token(content: &str) -> String {
    let Some(start) = content.find(VOICE_FX_SHARE_PREFIX) else {
        return content.to_owned();
    };
    let rest = &content[start + VOICE_FX_SHARE_PREFIX.len()..];
    let end = start
        + VOICE_FX_SHARE_PREFIX.len()
        + rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let before = content[..start].trim_end();
    let after = content[end..].trim_start();
    match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (false, true) => before.to_owned(),
        (true, false) => after.to_owned(),
        (false, false) => format!("{before} {after}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_voice::voice_fx::VoiceFxPreset;

    #[test]
    fn share_round_trip_preserves_params_and_strips_private_id() {
        let mut recipe = VoiceFxPreset::Robot.recipe();
        recipe.meta.id = "custom:private-local-id".into();
        let token = encode_voice_fx_share(&recipe).expect("encode ok");
        assert!(token.starts_with(VOICE_FX_SHARE_PREFIX));
        assert!(token.len() <= MAX_SHARE_TOKEN_LEN);

        let parsed = parse_voice_fx_share(&format!("Check this {token} out")).expect("parse ok");
        assert_eq!(parsed.name, recipe.meta.name);
        assert_eq!(parsed.params, recipe.params.sanitized());
        assert!(parsed.to_recipe().meta.id.is_empty());
        assert_eq!(
            strip_voice_fx_share_token(&format!("Check this {token} out")),
            "Check this out"
        );
    }

    #[test]
    fn share_rejects_untrusted_malformed_or_unsupported_tokens() {
        assert!(parse_voice_fx_share("gravecord-vfx:v2:AAAA").is_none());
        assert!(parse_voice_fx_share("gravecord-vfx:v1:!!!not-base64!!!").is_none());
        assert!(
            parse_voice_fx_share(&format!("{VOICE_FX_SHARE_PREFIX}{}", "A".repeat(2000))).is_none()
        );
        let bad_ver = URL_SAFE_NO_PAD.encode(br##"{"v":99,"name":"X","category":"C","emoji":"E","accent_color":"#112233","params":{}}"##);
        assert!(parse_voice_fx_share(&format!("{VOICE_FX_SHARE_PREFIX}{bad_ver}")).is_none());
    }
}
