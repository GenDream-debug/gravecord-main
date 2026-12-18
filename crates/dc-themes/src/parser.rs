//! Pure-Rust CSS stylesheet parser & evaluator built on `cssparser 0.37`.
//! Extracts `@import` links, `@font-face` rules, custom properties (`--*`) across `:root` / `body` /
//! `.theme-*` / `@media` / `@container style(...)`, fonts, backgrounds, gradients, and diagnostics.

use crate::aliases::expand_aliases;
use crate::color::{eval_numeric, parse_color, split_top_level};
use crate::layout::{
    LABEL_PROPS, PANEL_PROPS, Panel, PanelLabel, PanelLabelSlot, PanelLabels, ThemeLayout,
    ThemeRadii, derive_layout, derive_radii, discord_length_default, eval_length,
    expand_box_shorthand, panel_of_class, parse_css_content, parse_font_weight,
};
use cssparser::{Parser, ParserInput, Token};
use dc_tokens::Theme;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

fn default_true() -> bool {
    true
}

/// A single parsed `@font-face` entry (e.g. from Google Fonts CSS or inline `@font-face`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontFaceSpec {
    pub family: String,
    pub url: String,
    pub weight: u16,
    pub italic: bool,
    /// True when no `unicode-range` is declared or when it covers Basic Latin (`U+0020..=U+007E`).
    #[serde(default = "default_true")]
    pub covers_basic_latin: bool,
}

/// A parsed `linear-gradient(...)` stop `(packed_0xRRGGBBAA, position_0_to_1)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GradientSpec {
    pub angle_deg: f32,
    pub stops: Vec<(u32, f32)>,
}

/// Extracted window background (ClearVision / FrostedGlass / Translucence / gradient themes).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThemeBackground {
    /// Remote or `file://` image URL from `--background-image` or `body`/`#app-mount` `background-image`.
    pub image_url: Option<String>,
    /// Linear gradient fallback / backdrop from `background-image: linear-gradient(...)`.
    pub gradient: Option<GradientSpec>,
    /// Optional blur radius in logical pixels (`--background-blur`).
    pub blur_px: f32,
    /// Optional tint/shading overlay color (`0xRRGGBBAA`, e.g. `--background-shading` or `--backdrop-overlay`).
    pub shading: Option<u32>,
    /// Optional overall wallpaper opacity (`0.0..=1.0`, default `1.0`).
    pub opacity: f32,
}

impl ThemeBackground {
    pub fn is_active(&self) -> bool {
        self.image_url.is_some() || self.gradient.is_some()
    }
}

/// Transparent compatibility summary shown in Settings -> Themes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeDiagnostics {
    pub total_rules: usize,
    pub matched_rules: usize,
    pub unsupported_rules: usize,
    pub resolved_tokens: usize,
    pub custom_vars_count: usize,
    pub font_faces_count: usize,
    pub import_urls: Vec<String>,
    /// Sample of selector/rule patterns that target Chromium DOM layout rather than tokens.
    pub unsupported_samples: Vec<String>,
}

/// Home tile paint is separate from the full-window wallpaper.
#[derive(Clone, Debug, PartialEq)]
pub enum HomeFill {
    Solid(u32),
    Gradient(GradientSpec),
    Image { url: String, contain: bool },
}

fn home_fill(vars: &HashMap<String, String>) -> Option<HomeFill> {
    let get = |name: &str| vars.get(name).map_or("", |v| v.trim());
    match get("--custom-dms-background") {
        "color" => {
            let paint = get("--dms-background-color");
            if let Some(color) = parse_color(paint) {
                return Some(HomeFill::Solid(color));
            }
            crate::color::strip_func(paint, "linear-gradient")?;
            parse_linear_gradient(paint).map(HomeFill::Gradient)
        }
        "image" => {
            let paint = get("--dms-background-image-url");
            crate::color::strip_func(paint, "url")?;
            let url = extract_css_url(paint)?;
            Some(HomeFill::Image {
                url,
                contain: get("--dms-background-image-size") == "contain",
            })
        }
        _ => None,
    }
}

/// Fully compiled theme state ready for `ui::color`, font loader, and backdrop rendering.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedTheme {
    /// Overridden Discord design tokens (`--token-name` -> packed `0xRRGGBBAA`).
    pub tokens: HashMap<String, u32>,
    /// All resolved raw custom property strings (`--*` -> expanded value).
    pub vars: HashMap<String, String>,
    /// Optional UI font family (`--font-primary` / `--font` / `body { font-family }`).
    pub ui_font: Option<String>,
    /// Optional base UI font weight (`body { font-weight }`, e.g. `300`).
    pub ui_font_weight: Option<u16>,
    /// Optional monospace font family (`--font-code` / `--code-font`).
    pub code_font: Option<String>,
    /// Parsed `@font-face` declarations discovered in the stylesheet(s).
    pub font_faces: Vec<FontFaceSpec>,
    /// Window wallpaper / gradient / blur / shading configuration.
    pub background: ThemeBackground,
    /// Floating-panel geometry, when the theme spaces the main window's panels apart.
    pub layout: Option<ThemeLayout>,
    /// Overridden corner radii from `--radius-*` variables, universal `border-radius`, and avatar/rail masks.
    pub radii: ThemeRadii,
    /// Small border labels extracted from `::before` / `::after { content: "..." }` on known panels.
    pub panel_labels: PanelLabels,
    /// A theme can style the direct messages tile independently of the window.
    pub home_fill: Option<HomeFill>,
    /// Diagnostic counts & warnings for the user.
    pub diagnostics: ThemeDiagnostics,
}

/// A property declared on the body or the app overrides an inherited
/// value before specificity or importance are compared on that element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VariableScope {
    Root,
    Body,
    App,
    Universal,
}

#[derive(Clone, Debug)]
struct RawDecl {
    scope: VariableScope,
    name: String,
    value: String,
    important: bool,
    specificity: u16,
    order: usize,
}

/// A `border-radius` declared under a universal selector (`*` or `*:not(...)`).
#[derive(Clone, Debug)]
struct UniversalRadiusDecl {
    decl: RawDecl,
    excludes_avatars: bool,
}

/// A box property declared on one of the main window's panels (`layout::Panel`).
#[derive(Clone, Debug)]
struct PanelDecl {
    panel: Panel,
    decl: RawDecl,
}

/// A property declared on a panel's `::before` / `::after` pseudo-element.
#[derive(Clone, Debug)]
struct LabelDecl {
    slot: PanelLabelSlot,
    hover: bool,
    decl: RawDecl,
}

#[derive(Clone, Debug)]
struct ContainerBlock {
    conds: Vec<ContainerCond>,
    decls: Vec<RawDecl>,
    bg_decls: Vec<RawDecl>,
    font_decls: Vec<RawDecl>,
    panel_decls: Vec<PanelDecl>,
    label_decls: Vec<LabelDecl>,
    universal_radius_decls: Vec<UniversalRadiusDecl>,
}

#[derive(Clone, Debug)]
struct ContainerCond {
    negated: bool,
    var_name: String,
    expected: String,
}

#[derive(Default)]
struct CollectState {
    imports: Vec<String>,
    font_faces: Vec<FontFaceSpec>,
    var_decls: Vec<RawDecl>,
    bg_decls: Vec<RawDecl>,
    font_decls: Vec<RawDecl>,
    panel_decls: Vec<PanelDecl>,
    label_decls: Vec<LabelDecl>,
    universal_radius_decls: Vec<UniversalRadiusDecl>,
    total_rules: usize,
    matched_rules: usize,
    unsupported_rules: usize,
    unsupported_samples: Vec<String>,
    containers: Vec<ContainerBlock>,
    order_seq: usize,
}

/// Extracts all `@import` URLs in source order from a CSS stylesheet.
pub fn extract_imports(css: &str) -> Vec<String> {
    let mut state = CollectState::default();
    parse_sheet(css, Theme::Darker, &mut state, true);
    state.imports
}

/// Compiles one or more CSS stylesheets (in cascade order: imported base first, then theme, then QuickCSS)
/// against `base_theme` (`Dark`, `Light`, `Darker`, `Midnight`).
pub fn compile_stylesheets(sources: &[&str], base_theme: Theme) -> ResolvedTheme {
    let mut state = CollectState::default();
    for css in sources {
        parse_sheet(css, base_theme, &mut state, false);
    }

    // Pass 1: resolve unconditional custom properties (`--*`) so `@container style(--colors: on)` can be tested.
    let mut raw_vars = apply_decl_cascade(&state.var_decls);
    let mut resolved_vars = resolve_all_vars(&raw_vars, base_theme);

    // Pass 2: evaluate `@container style(...)` blocks against Pass 1 variables and re-cascade matching blocks!
    let mut extra_vars = state.var_decls.clone();
    let mut extra_bg = state.bg_decls.clone();
    let mut extra_font = state.font_decls.clone();
    let mut extra_panel = state.panel_decls.clone();
    let mut extra_labels = state.label_decls.clone();
    let mut extra_universal_radius = state.universal_radius_decls.clone();
    let mut activated_any = false;
    for block in &state.containers {
        if eval_container_conds(&block.conds, &resolved_vars) {
            activated_any = true;
            extra_vars.extend(block.decls.iter().cloned());
            extra_bg.extend(block.bg_decls.iter().cloned());
            extra_font.extend(block.font_decls.iter().cloned());
            extra_panel.extend(block.panel_decls.iter().cloned());
            extra_labels.extend(block.label_decls.iter().cloned());
            extra_universal_radius.extend(block.universal_radius_decls.iter().cloned());
        }
    }
    if activated_any {
        raw_vars = apply_decl_cascade(&extra_vars);
        resolved_vars = resolve_all_vars(&raw_vars, base_theme);
    }

    // Parse every resolved custom property that evaluates to a CSS color into our token table.
    let mut tokens = HashMap::new();
    for (name, value) in &resolved_vars {
        if let Some(color) = parse_color(value) {
            tokens.insert(name.clone(), color);
        } else if let Some(rgb_color) = parse_bare_rgb_triplet(value) {
            // Many Discord/Vencord themes define `--brand-experiment: 88, 101, 242;`
            if is_color_like_var(name) {
                tokens.insert(name.clone(), rgb_color);
            }
        }
    }

    // Apply bidirectional Legacy BetterDiscord <-> Visual Refresh token aliases without clobbering explicit tokens.
    expand_aliases(&mut tokens);
    spoiler_tokens(&mut tokens, &state.var_decls, base_theme);

    // Resolve UI & code fonts (custom vars take precedence, then `body { font-family }`).
    let font_props = apply_decl_cascade(&extra_font);
    let ui_font = extract_ui_font(&resolved_vars, &font_props);
    let ui_font_weight = font_props.get("font-weight").and_then(|v| {
        let expanded = expand_var_expr(
            v,
            &resolved_vars,
            &mut HashMap::new(),
            &mut HashSet::new(),
            base_theme,
        );
        parse_font_weight(&expanded)
    });
    let code_font = extract_code_font(&resolved_vars);

    // Resolve background image / gradient / blur / shading.
    let background = extract_background(&resolved_vars, &extra_bg);

    // Order `@font-face` subsets so Basic Latin registers ahead of non-Latin subsets
    // (`latin-ext`, `cyrillic`, `greek`, `vietnamese`) without dropping non-Latin scripts.
    let font_faces = order_font_faces(state.font_faces);

    // Cascade universal `border-radius` declarations (`*` / `*:not(...)`).
    let universal_radius =
        resolve_universal_radius(&extra_universal_radius, &resolved_vars, base_theme);
    let universal_radius_important = universal_radius.and_then(|(v, imp, _)| imp.then_some(v));

    // Floating-panel geometry from the rules aimed at the main window's panels.
    let resolved_panel_props = panel_props(&extra_panel, &resolved_vars, base_theme);
    let layout = derive_layout(
        &resolved_panel_props,
        crate::layout::ThemeShell::from_vars(&resolved_vars),
        universal_radius_important,
    );
    let radii = derive_radii(&resolved_vars, &resolved_panel_props, universal_radius);
    let panel_labels = derive_panel_labels(&extra_labels, &resolved_vars, base_theme);

    let custom_vars_count = resolved_vars.len();
    let resolved_tokens = tokens.len();
    let font_faces_count = font_faces.len();

    ResolvedTheme {
        home_fill: layout.and_then(|_| home_fill(&resolved_vars)),
        tokens,
        vars: resolved_vars,
        ui_font,
        ui_font_weight,
        code_font,
        font_faces,
        background,
        layout,
        radii,
        panel_labels,
        diagnostics: ThemeDiagnostics {
            total_rules: state.total_rules,
            matched_rules: state.matched_rules,
            unsupported_rules: state.unsupported_rules,
            resolved_tokens,
            custom_vars_count,
            font_faces_count,
            import_urls: state.imports,
            unsupported_samples: state.unsupported_samples,
        },
    }
}

/// The variables a spoiler is painted with, and the token each one reads.
const SPOILER_TOKENS: [(&str, &str); 3] = [
    (
        "--__spoiler-background-color--hidden",
        "--spoiler-hidden-background",
    ),
    (
        "--__spoiler-background-color--hidden--hover",
        "--spoiler-hidden-background-hover",
    ),
    (
        "--__spoiler-background-color--revealed",
        "--background-mod-subtle",
    ),
];

/// Discord declares a spoiler's colors on `:root` (`--__spoiler-background-color--hidden:
/// var(--spoiler-hidden-background)`), so the token is read there once and everything below inherits the result. A
/// theme that sets the token lower down changes nothing: on `body`, or in a `@container` block, which never matches
/// the root itself. Midnight does that, with yellow as a placeholder.
fn spoiler_tokens(tokens: &mut HashMap<String, u32>, decls: &[RawDecl], base_theme: Theme) {
    let at_root: Vec<RawDecl> = decls
        .iter()
        .filter(|decl| decl.scope == VariableScope::Root)
        .cloned()
        .collect();
    let raw = apply_decl_cascade(&at_root);
    for (painted, token) in SPOILER_TOKENS {
        let color = tokens.get(painted).copied().or_else(|| {
            raw.contains_key(token)
                .then(|| {
                    resolve_var_key(
                        token,
                        &raw,
                        &mut HashMap::new(),
                        &mut HashSet::new(),
                        base_theme,
                    )
                })
                .and_then(|value| parse_color(&value))
        });
        // The app paints the cover with the plain token.
        let names = [painted, token];
        let names = if token == "--background-mod-subtle" {
            &names[..1]
        } else {
            &names[..]
        };
        for name in names {
            match color {
                Some(color) => tokens.insert((*name).to_owned(), color),
                None => tokens.remove(*name),
            };
        }
    }
}

fn parse_sheet(css: &str, base_theme: Theme, state: &mut CollectState, imports_only: bool) {
    let mut input = ParserInput::new(css);
    let mut parser = Parser::new(&mut input);
    parse_rule_list(&mut parser, base_theme, state, imports_only, None);
}

fn parse_rule_list(
    parser: &mut Parser<'_, '_>,
    base_theme: Theme,
    state: &mut CollectState,
    imports_only: bool,
    active_container: Option<&mut ContainerBlock>,
) {
    let mut active_container = active_container;
    while !parser.is_exhausted() {
        let start = parser.position();
        let Ok(tok) = parser.next().cloned() else {
            break;
        };
        match tok {
            Token::AtKeyword(ref kw) => {
                let kw_lower = kw.to_ascii_lowercase();
                parse_at_rule(parser, &kw_lower, base_theme, state, imports_only);
            }
            Token::Semicolon => {}
            _ => {
                // Qualified rule: read prelude up to '{' or ';'
                let prelude_start = start;
                skip_nested_if_needed(parser, &tok);
                let mut hit_block = false;
                let mut prelude_end = parser.position();
                while !parser.is_exhausted() {
                    let pos_before = parser.position();
                    match parser.next().cloned() {
                        Ok(Token::CurlyBracketBlock) => {
                            prelude_end = pos_before;
                            hit_block = true;
                            break;
                        }
                        Ok(Token::Semicolon) => {
                            break;
                        }
                        Ok(other) => {
                            skip_nested_if_needed(parser, &other);
                        }
                        Err(_) => break,
                    }
                }
                if !hit_block {
                    continue;
                }
                let selector = parser.slice(prelude_start..prelude_end).trim().to_owned();
                if imports_only {
                    let _ = parser.parse_nested_block(|nested| {
                        skip_block(nested);
                        Ok::<_, cssparser::ParseError<'_, ()>>(())
                    });
                    continue;
                }
                state.total_rules += 1;
                let scope = match_selector_scope(&selector, base_theme);
                let panels = if scope.is_none() {
                    match_panel_selectors(&selector, base_theme)
                } else {
                    Vec::new()
                };
                let label_targets = if scope.is_none() && panels.is_empty() {
                    match_panel_label_selectors(&selector, base_theme)
                } else {
                    Vec::new()
                };
                let _ = parser.parse_nested_block(|nested| {
                    if let Some(scope) = scope {
                        state.matched_rules += 1;
                        let decls = parse_declaration_block(nested);
                        for (name, value, important) in decls {
                            state.order_seq += 1;
                            let order = state.order_seq;
                            if name.starts_with("--") {
                                let d = RawDecl {
                                    scope: scope.target,
                                    name,
                                    value,
                                    important,
                                    specificity: scope.specificity,
                                    order,
                                };
                                if let Some(ref mut cb) = active_container {
                                    cb.decls.push(d);
                                } else {
                                    state.var_decls.push(d);
                                }
                            } else if scope.allow_bg
                                && matches!(name.as_str(), "background" | "background-image")
                            {
                                let d = RawDecl {
                                    scope: VariableScope::Root,
                                    name,
                                    value,
                                    important,
                                    specificity: scope.specificity,
                                    order,
                                };
                                if let Some(ref mut cb) = active_container {
                                    cb.bg_decls.push(d);
                                } else {
                                    state.bg_decls.push(d);
                                }
                            } else if scope.allow_font
                                && matches!(name.as_str(), "font-family" | "font-weight")
                            {
                                let d = RawDecl {
                                    scope: VariableScope::Root,
                                    name,
                                    value,
                                    important,
                                    specificity: scope.specificity,
                                    order,
                                };
                                if let Some(ref mut cb) = active_container {
                                    cb.font_decls.push(d);
                                } else {
                                    state.font_decls.push(d);
                                }
                            } else if scope.allow_universal_radius && name == "border-radius" {
                                let d = UniversalRadiusDecl {
                                    decl: RawDecl {
                                        scope: VariableScope::Universal,
                                        name,
                                        value,
                                        important,
                                        specificity: scope.specificity,
                                        order,
                                    },
                                    excludes_avatars: scope.excludes_avatars,
                                };
                                if let Some(ref mut cb) = active_container {
                                    cb.universal_radius_decls.push(d);
                                } else {
                                    state.universal_radius_decls.push(d);
                                }
                            }
                        }
                    } else if !panels.is_empty() {
                        state.matched_rules += 1;
                        let (decls, nested_rules) = parse_declaration_block_with_nested(nested);
                        for (name, value, important) in decls {
                            if !PANEL_PROPS.contains(&name.as_str()) {
                                continue;
                            }
                            for (longhand, side) in expand_box_shorthand(&name, &value) {
                                for &(panel, specificity) in &panels {
                                    state.order_seq += 1;
                                    // The shorthand in Midnight's popup rules is a solid fill.
                                    // Put it on the same cascade as background-color, leaving
                                    // panel images and gradients to the regular background code.
                                    let name = if longhand == "background" {
                                        if !matches!(
                                            panel,
                                            Panel::Menu
                                                | Panel::Tooltip
                                                | Panel::Picker
                                                | Panel::Autocomplete
                                                | Panel::Inbox
                                                | Panel::Toolbar
                                                | Panel::Suggestions
                                        ) {
                                            continue;
                                        }
                                        "background-color".to_owned()
                                    } else {
                                        longhand.clone()
                                    };
                                    let d = PanelDecl {
                                        panel,
                                        decl: RawDecl {
                                            scope: VariableScope::Root,
                                            name,
                                            value: side.clone(),
                                            important,
                                            specificity,
                                            order: state.order_seq,
                                        },
                                    };
                                    if let Some(ref mut cb) = active_container {
                                        cb.panel_decls.push(d);
                                    } else {
                                        state.panel_decls.push(d);
                                    }
                                }
                            }
                        }
                        for (nested_sel, nested_decls) in nested_rules {
                            if let Some(hover) = match_nested_label_pseudo(&nested_sel) {
                                push_label_decls(
                                    &panels
                                        .iter()
                                        .filter_map(|&(panel, spec)| {
                                            PanelLabelSlot::from_panel(panel).map(|slot| {
                                                (slot, hover, spec + if hover { 10 } else { 0 })
                                            })
                                        })
                                        .collect::<Vec<_>>(),
                                    nested_decls,
                                    state,
                                    &mut active_container,
                                );
                            }
                        }
                    } else if !label_targets.is_empty() {
                        state.matched_rules += 1;
                        let decls = parse_declaration_block(nested);
                        push_label_decls(&label_targets, decls, state, &mut active_container);
                    } else {
                        state.unsupported_rules += 1;
                        if state.unsupported_samples.len() < 12 && !selector.is_empty() {
                            let compact = selector.split_whitespace().collect::<Vec<_>>().join(" ");
                            let clipped = if compact.len() > 72 {
                                format!("{}...", &compact[..compact.floor_char_boundary(69)])
                            } else {
                                compact
                            };
                            if !state.unsupported_samples.contains(&clipped) {
                                state.unsupported_samples.push(clipped);
                            }
                        }
                        skip_block(nested);
                    }
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
            }
        }
    }
}

fn parse_at_rule(
    parser: &mut Parser<'_, '_>,
    kw_lower: &str,
    base_theme: Theme,
    state: &mut CollectState,
    imports_only: bool,
) {
    let prelude_start = parser.position();
    let mut prelude_end = prelude_start;
    let mut has_block = false;
    while !parser.is_exhausted() {
        let pos_before = parser.position();
        match parser.next().cloned() {
            Ok(Token::Semicolon) => {
                prelude_end = pos_before;
                break;
            }
            Ok(Token::CurlyBracketBlock) => {
                prelude_end = pos_before;
                has_block = true;
                break;
            }
            Ok(other) => {
                skip_nested_if_needed(parser, &other);
                prelude_end = parser.position();
            }
            Err(_) => break,
        }
    }
    let prelude = parser.slice(prelude_start..prelude_end).trim().to_owned();

    match kw_lower {
        "import" => {
            if let Some(url) = extract_css_url(&prelude) {
                state.imports.push(url);
            }
            if has_block {
                let _ = parser.parse_nested_block(|nested| {
                    skip_block(nested);
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
            }
        }
        "font-face" if has_block && !imports_only => {
            let _ = parser.parse_nested_block(|nested| {
                let decls = parse_declaration_block(nested);
                if let Some(spec) = build_font_face(&decls) {
                    state.font_faces.push(spec);
                }
                Ok::<_, cssparser::ParseError<'_, ()>>(())
            });
        }
        // `@property --x { initial-value: v }`: the value a toggle has when no rule sets it, below every rule.
        "property" if has_block && !imports_only => {
            let name = prelude.trim().to_owned();
            let _ = parser.parse_nested_block(|nested| {
                for (prop, value, _) in parse_declaration_block(nested) {
                    if prop == "initial-value" && name.starts_with("--") {
                        state.var_decls.push(RawDecl {
                            scope: VariableScope::Root,
                            name: name.clone(),
                            value,
                            important: false,
                            specificity: 0,
                            order: 0,
                        });
                    }
                }
                Ok::<_, cssparser::ParseError<'_, ()>>(())
            });
        }
        "media" if has_block => {
            let matches_media = imports_only || media_matches(&prelude, base_theme);
            let _ = parser.parse_nested_block(|nested| {
                if matches_media {
                    parse_rule_list(nested, base_theme, state, imports_only, None);
                } else {
                    skip_block(nested);
                }
                Ok::<_, cssparser::ParseError<'_, ()>>(())
            });
        }
        "supports" | "layer" if has_block => {
            let _ = parser.parse_nested_block(|nested| {
                parse_rule_list(nested, base_theme, state, imports_only, None);
                Ok::<_, cssparser::ParseError<'_, ()>>(())
            });
        }
        "container" if has_block && !imports_only => {
            if let Some(conds) = parse_container_style_conds(&prelude) {
                let mut block = ContainerBlock {
                    conds,
                    decls: Vec::new(),
                    bg_decls: Vec::new(),
                    font_decls: Vec::new(),
                    panel_decls: Vec::new(),
                    label_decls: Vec::new(),
                    universal_radius_decls: Vec::new(),
                };
                let _ = parser.parse_nested_block(|nested| {
                    parse_rule_list(nested, base_theme, state, false, Some(&mut block));
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
                state.containers.push(block);
            } else {
                let _ = parser.parse_nested_block(|nested| {
                    skip_block(nested);
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
            }
        }
        _ => {
            if has_block {
                let _ = parser.parse_nested_block(|nested| {
                    skip_block(nested);
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
            }
        }
    }
}

fn skip_nested_if_needed(parser: &mut Parser<'_, '_>, tok: &Token<'_>) {
    if matches!(
        tok,
        Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock
    ) {
        let _ = parser.parse_nested_block(|nested| {
            skip_block(nested);
            Ok::<_, cssparser::ParseError<'_, ()>>(())
        });
    }
}

fn skip_block(parser: &mut Parser<'_, '_>) {
    while let Ok(tok) = parser.next().cloned() {
        skip_nested_if_needed(parser, &tok);
    }
}

type ParsedDecl = (String, String, bool);
type NestedRule = (String, Vec<ParsedDecl>);

fn parse_declaration_block(parser: &mut Parser<'_, '_>) -> Vec<ParsedDecl> {
    parse_declaration_block_inner(parser, false).0
}

fn parse_declaration_block_with_nested(
    parser: &mut Parser<'_, '_>,
) -> (Vec<ParsedDecl>, Vec<NestedRule>) {
    parse_declaration_block_inner(parser, true)
}

/// Parses `prop: value [!important];` declarations inside a `{ ... }` block.
/// When `capture_nested` is true, nested `&... { ... }` rules are also collected.
fn parse_declaration_block_inner(
    parser: &mut Parser<'_, '_>,
    capture_nested: bool,
) -> (Vec<ParsedDecl>, Vec<NestedRule>) {
    let mut out = Vec::new();
    let mut nested_out = Vec::new();
    while !parser.is_exhausted() {
        let start = parser.position();
        let Ok(tok) = parser.next().cloned() else {
            break;
        };
        match tok {
            Token::Ident(ref name) => {
                let prop_name = name.to_string();
                // Expect ':'
                match parser.next() {
                    Ok(Token::Colon) => {}
                    Ok(Token::CurlyBracketBlock) => {
                        let _ = parser.parse_nested_block(|nested| {
                            skip_block(nested);
                            Ok::<_, cssparser::ParseError<'_, ()>>(())
                        });
                        continue;
                    }
                    Ok(Token::Semicolon) | Err(_) => continue,
                    Ok(_) => {
                        skip_until_semi_or_block(parser);
                        continue;
                    }
                }
                let val_start = parser.position();
                let mut val_end = val_start;
                let mut nested_block = false;
                while !parser.is_exhausted() {
                    let pos_before = parser.position();
                    match parser.next().cloned() {
                        Ok(Token::Semicolon) => {
                            val_end = pos_before;
                            break;
                        }
                        Ok(Token::CurlyBracketBlock) => {
                            nested_block = true;
                            let _ = parser.parse_nested_block(|nested| {
                                skip_block(nested);
                                Ok::<_, cssparser::ParseError<'_, ()>>(())
                            });
                            break;
                        }
                        Ok(other) => {
                            skip_nested_if_needed(parser, &other);
                            val_end = parser.position();
                        }
                        Err(_) => break,
                    }
                }
                if nested_block {
                    continue;
                }
                let raw_val = parser.slice(val_start..val_end).trim();
                let (clean_val, important) = strip_important(raw_val);
                if !clean_val.is_empty() {
                    let norm_name = if prop_name.starts_with("--") {
                        prop_name
                    } else {
                        prop_name.to_ascii_lowercase()
                    };
                    out.push((norm_name, clean_val.to_owned(), important));
                }
            }
            Token::Delim('&') if capture_nested => {
                let mut sel_end = parser.position();
                let mut hit_block = false;
                while !parser.is_exhausted() {
                    let pos_before = parser.position();
                    match parser.next().cloned() {
                        Ok(Token::CurlyBracketBlock) => {
                            sel_end = pos_before;
                            hit_block = true;
                            break;
                        }
                        Ok(Token::Semicolon) => break,
                        Ok(other) => {
                            skip_nested_if_needed(parser, &other);
                            sel_end = parser.position();
                        }
                        Err(_) => break,
                    }
                }
                if hit_block {
                    let sel = parser.slice(start..sel_end).trim().to_owned();
                    let _ = parser.parse_nested_block(|nested| {
                        let decls = parse_declaration_block(nested);
                        if !decls.is_empty() {
                            nested_out.push((sel, decls));
                        }
                        Ok::<_, cssparser::ParseError<'_, ()>>(())
                    });
                }
            }
            Token::CurlyBracketBlock => {
                let _ = parser.parse_nested_block(|nested| {
                    skip_block(nested);
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
            }
            Token::Semicolon => {}
            _ => {
                skip_until_semi_or_block(parser);
            }
        }
    }
    (out, nested_out)
}

fn skip_until_semi_or_block(parser: &mut Parser<'_, '_>) {
    while let Ok(tok) = parser.next().cloned() {
        match tok {
            Token::Semicolon => break,
            Token::CurlyBracketBlock => {
                let _ = parser.parse_nested_block(|nested| {
                    skip_block(nested);
                    Ok::<_, cssparser::ParseError<'_, ()>>(())
                });
                break;
            }
            other => skip_nested_if_needed(parser, &other),
        }
    }
}

fn strip_important(s: &str) -> (&str, bool) {
    let trimmed = s.trim();
    if let Some(idx) = trimmed.rfind('!')
        && trimmed[idx + 1..].trim().eq_ignore_ascii_case("important")
    {
        return (trimmed[..idx].trim(), true);
    }
    (trimmed, false)
}

#[derive(Clone, Copy)]
struct ScopeMatch {
    target: VariableScope,
    specificity: u16,
    allow_bg: bool,
    allow_font: bool,
    allow_universal_radius: bool,
    excludes_avatars: bool,
}

fn push_label_decls(
    targets: &[(PanelLabelSlot, bool, u16)],
    decls: Vec<(String, String, bool)>,
    state: &mut CollectState,
    active_container: &mut Option<&mut ContainerBlock>,
) {
    for (name, value, important) in decls {
        if !LABEL_PROPS.contains(&name.as_str()) {
            continue;
        }
        for (longhand, side) in expand_box_shorthand(&name, &value) {
            let prop_name = if longhand == "background" {
                "background-color".to_owned()
            } else {
                longhand
            };
            for &(slot, hover, specificity) in targets {
                state.order_seq += 1;
                let d = LabelDecl {
                    slot,
                    hover,
                    decl: RawDecl {
                        scope: VariableScope::Root,
                        name: prop_name.clone(),
                        value: side.clone(),
                        important,
                        specificity,
                        order: state.order_seq,
                    },
                };
                if let Some(cb) = active_container.as_deref_mut() {
                    cb.label_decls.push(d);
                } else {
                    state.label_decls.push(d);
                }
            }
        }
    }
}

fn match_nested_label_pseudo(selector_list: &str) -> Option<bool> {
    let cleaned = strip_css_comments(selector_list);
    for raw in split_top_level(&cleaned, ',') {
        let compact: String = raw
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        match compact.as_str() {
            "&::after" | "&:after" | "&::before" | "&:before" => return Some(false),
            "&:hover::after" | "&:hover:after" | "&:hover::before" | "&:hover:before" => {
                return Some(true);
            }
            _ => {}
        }
    }
    None
}

fn strip_css_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("*/") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Evaluates whether a CSS selector list applies to Gravecord's global root/theme scope.
fn match_selector_scope(selector_list: &str, base_theme: Theme) -> Option<ScopeMatch> {
    let cleaned = strip_css_comments(selector_list);
    let mut best: Option<ScopeMatch> = None;
    for raw_sel in split_top_level(&cleaned, ',') {
        if let Some(m) = match_single_selector(raw_sel.trim(), base_theme) {
            best = Some(match best {
                Some(prev) => {
                    let excludes_avatars =
                        match (prev.allow_universal_radius, m.allow_universal_radius) {
                            (true, true) => prev.excludes_avatars && m.excludes_avatars,
                            (true, false) => prev.excludes_avatars,
                            (false, true) => m.excludes_avatars,
                            (false, false) => false,
                        };
                    ScopeMatch {
                        target: prev.target.max(m.target),
                        specificity: (prev.target, prev.specificity)
                            .max((m.target, m.specificity))
                            .1,
                        allow_bg: prev.allow_bg || m.allow_bg,
                        allow_font: prev.allow_font || m.allow_font,
                        allow_universal_radius: prev.allow_universal_radius
                            || m.allow_universal_radius,
                        excludes_avatars,
                    }
                }
                None => m,
            });
        }
    }
    best
}

/// Recognize only these relationships, leaving unrelated ancestors to
/// the unsupported-selector diagnostics. Root scopes are checked below.
fn interaction_selector(parts: &[&str]) -> Option<(Panel, usize)> {
    let hover = match parts {
        [.., ".wrapper_TNyK-N:hover", ".link_TNyK-N"] => (Panel::ChannelHover, 2),
        [.., ".wrapper_TNyK-N:hover", ".unread_TNyK-N"] => (Panel::UnreadDotHover, 2),
        [.., ".typeThread_TNyK-N", ".unread_TNyK-N"] => (Panel::ThreadDot, 2),
        [
            ..,
            ".wrapper_TNyK-N.typeThread_TNyK-N:hover",
            ".unread_TNyK-N",
        ] => (Panel::ThreadDotHover, 2),
        [.., ".side_6zZYhF", ".item_6zZYhF:hover"] => (Panel::SettingsHover, 2),
        [
            ..,
            ".vc-switch-container",
            ".vc-switch-slider",
            "rect[fill='white']" | "rect[fill=\"white\"]",
        ] => (Panel::PluginThumbOff, 3),
        [
            ..,
            ".vc-switch-container.vc-switch-checked",
            ".vc-switch-slider",
            "rect[fill='white']" | "rect[fill=\"white\"]",
        ] => (Panel::PluginThumbOn, 3),
        [.., ".svg_hqZPsU", "mask"] => (Panel::GuildIconMask, 2),
        [.., ".wrapper_XpIUHy", "svg", "foreignObject"] => (Panel::Avatar, 3),
        [.., ".svg_XpIUHy", "foreignObject"] => (Panel::Avatar, 2),
        [.., ".svg_XpIUHy", "rect" | "circle" | "g"] => (Panel::AvatarStatusHide, 2),
        [.., ".chat_z_gUBg", ".subtitleContainer_z_gUBg"] => (Panel::ChatHeader, 2),
        [.., ".content_z_gUBg", ".membersWrap_86es0b"] => (Panel::Members, 2),
        _ => return None,
    };
    Some(hover)
}

/// Recognizes `::before` / `::after` (and `:hover::after` etc.) on known main-window panels for border labels.
fn match_panel_label_selectors(
    selector_list: &str,
    base_theme: Theme,
) -> Vec<(PanelLabelSlot, bool, u16)> {
    let cleaned = strip_css_comments(selector_list);
    let mut out: Vec<(PanelLabelSlot, bool, u16)> = Vec::new();
    for raw_sel in split_top_level(&cleaned, ',') {
        let segments: Vec<&str> = raw_sel
            .split(|c: char| c.is_ascii_whitespace() || c == '>')
            .filter(|s| !s.is_empty())
            .collect();
        let Some((&last, rest)) = segments.split_last() else {
            continue;
        };
        let lower = last.to_ascii_lowercase();
        let (base_len, hover) = if let Some(prefix) = lower
            .strip_suffix(":hover::after")
            .or_else(|| lower.strip_suffix(":hover:after"))
            .or_else(|| lower.strip_suffix(":hover::before"))
            .or_else(|| lower.strip_suffix(":hover:before"))
        {
            (prefix.len(), true)
        } else if let Some(prefix) = lower
            .strip_suffix("::after")
            .or_else(|| lower.strip_suffix(":after"))
            .or_else(|| lower.strip_suffix("::before"))
            .or_else(|| lower.strip_suffix(":before"))
        {
            (prefix.len(), false)
        } else {
            continue;
        };
        let class_token = &last[..base_len];
        let Some(panel) = class_token.strip_prefix('.').and_then(panel_of_class) else {
            continue;
        };
        let Some(slot) = PanelLabelSlot::from_panel(panel) else {
            continue;
        };
        // Allow direct parent wrappers Discord puts around these panels (`.chat_z_gUBg > .subtitleContainer_z_gUBg`,
        // `.content_z_gUBg > .membersWrap_86es0b`) plus root scopes, rejecting unrelated sub-containers (e.g. DM VC).
        let (scopes, mut specificity) = match (panel, rest) {
            (Panel::ChatHeader, [prefix @ .., ".chat_z_gUBg"]) => (prefix, 20u16),
            (Panel::Members, [prefix @ .., ".content_z_gUBg"]) => (prefix, 20u16),
            (_, prefix) => (prefix, 10u16),
        };
        if hover {
            specificity = specificity.saturating_add(10);
        }
        let mut scoped = true;
        for seg in scopes {
            match match_single_selector(seg, base_theme) {
                Some(m) => specificity = specificity.saturating_add(m.specificity),
                None => {
                    scoped = false;
                    break;
                }
            }
        }
        if !scoped {
            continue;
        }
        match out.iter_mut().find(|(s, h, _)| *s == slot && *h == hover) {
            Some(entry) => entry.2 = entry.2.max(specificity),
            None => out.push((slot, hover, specificity)),
        }
    }
    out
}

/// The main-window panels a selector list styles (`layout::Panel`), each with its specificity: a selector counts when
/// its last compound names a known panel or message edge and everything before it is a root scope.
fn match_panel_selectors(selector_list: &str, base_theme: Theme) -> Vec<(Panel, u16)> {
    let cleaned = strip_css_comments(selector_list);
    let mut out: Vec<(Panel, u16)> = Vec::new();
    for raw_sel in split_top_level(&cleaned, ',') {
        let segments: Vec<&str> = raw_sel
            .split(|c: char| c.is_ascii_whitespace() || c == '>')
            .filter(|s| !s.is_empty())
            .collect();
        let (panel, scopes, mut specificity) =
            if let Some((panel, count)) = interaction_selector(&segments) {
                (
                    panel,
                    &segments[..segments.len() - count],
                    10u16 * count as u16,
                )
            } else {
                let Some((last, scopes)) = segments.split_last() else {
                    continue;
                };
                let Some(panel) = last.strip_prefix('.').and_then(panel_of_class) else {
                    continue;
                };
                (panel, scopes, 10u16)
            };
        let mut scoped = true;
        for seg in scopes {
            match match_single_selector(seg, base_theme) {
                Some(m) => specificity = specificity.saturating_add(m.specificity),
                None => {
                    scoped = false;
                    break;
                }
            }
        }
        if !scoped {
            continue;
        }
        match out.iter_mut().find(|(p, _)| *p == panel) {
            Some(entry) => entry.1 = entry.1.max(specificity),
            None => out.push((panel, specificity)),
        }
    }
    out
}

fn match_single_selector(sel: &str, base_theme: Theme) -> Option<ScopeMatch> {
    if sel.is_empty() {
        return None;
    }
    let is_light = base_theme == Theme::Light;
    let is_dark_family = !is_light;

    // Strip `:where(...)` / `:is(...)` wrapper when single-level (but keep `:not(...)` intact for compound check!)
    let normalized = sel.replace(":where(", " ").replace(":is(", " ");

    // Reject selectors targeting specific inner Discord components (those are structural DOM rules, not root tokens)
    let segments: Vec<&str> = normalized
        .split(|c: char| c.is_ascii_whitespace() || c == '>' || c == '+' || c == '~')
        .filter(|s| !s.is_empty() && *s != ")")
        .collect();
    if segments.is_empty() {
        return None;
    }

    let mut scope = VariableScope::Root;
    let mut specificity: u16 = 0;
    let mut allow_bg = false;
    let mut allow_font = false;
    let mut allow_universal_radius = false;
    let mut excludes_avatars = false;
    let mut saw_root_or_theme = false;

    for seg in segments {
        let mut s = seg.to_ascii_lowercase();
        while s.ends_with(')') && s.matches(')').count() > s.matches('(').count() {
            s.pop();
        }
        // Split compound selector like `body.theme-dark:not(.custom-user-profile-theme)` into pieces
        let mut cursor = s.as_str();
        let mut seg_has_universal = false;
        let mut seg_is_pseudo = false;
        while !cursor.is_empty() {
            if let Some(rest) = cursor.strip_prefix(":not(") {
                let close = find_matching_paren(&cursor[4..])
                    .map(|c| c - 1)
                    .unwrap_or(rest.len());
                let arg = rest[..close].trim();
                if arg == ".theme-light" && is_light {
                    return None;
                }
                if arg == ".theme-dark" && is_dark_family {
                    return None;
                }
                if arg.contains(".wrapper_xpiuhy")
                    || arg.contains(".avatar_2i8bfm")
                    || arg.contains(".container_pfdcf-")
                    || arg.contains(".replyavatar_2i8bfm")
                {
                    excludes_avatars = true;
                }
                // `.theme-dark:not(.custom-user-profile-theme)` matches the main app!
                cursor = rest.get(close + 1..).unwrap_or("");
                continue;
            }
            if let Some(rest) = cursor.strip_prefix(":root") {
                saw_root_or_theme = true;
                specificity = specificity.saturating_add(10);
                cursor = rest;
                continue;
            }
            if let Some(rest) = cursor.strip_prefix("html") {
                saw_root_or_theme = true;
                specificity = specificity.saturating_add(1);
                cursor = rest;
                continue;
            }
            if let Some(rest) = cursor.strip_prefix("body") {
                scope = scope.max(VariableScope::Body);
                saw_root_or_theme = true;
                allow_bg = true;
                allow_font = true;
                specificity = specificity.saturating_add(2);
                cursor = rest;
                continue;
            }
            if let Some(rest) = cursor.strip_prefix('*') {
                saw_root_or_theme = true;
                scope = scope.max(VariableScope::Universal);
                seg_has_universal = true;
                cursor = rest;
                continue;
            }
            if let Some(rest) = cursor.strip_prefix("#app-mount") {
                scope = scope.max(VariableScope::App);
                saw_root_or_theme = true;
                allow_bg = true;
                specificity = specificity.saturating_add(100);
                cursor = rest;
                continue;
            }
            if cursor.starts_with('.') {
                let end = cursor[1..]
                    .find(['.', '#', ':', '['])
                    .map_or(cursor.len(), |i| i + 1);
                let cls = &cursor[1..end];
                cursor = &cursor[end..];
                match cls {
                    "theme-dark" => {
                        if !is_dark_family {
                            return None;
                        }
                        saw_root_or_theme = true;
                        specificity = specificity.saturating_add(20);
                    }
                    "theme-darker" => {
                        if base_theme != Theme::Darker {
                            return None;
                        }
                        saw_root_or_theme = true;
                        specificity = specificity.saturating_add(25);
                    }
                    "theme-midnight" | "theme-amoled" | "theme-onyx" => {
                        if base_theme != Theme::Midnight {
                            return None;
                        }
                        saw_root_or_theme = true;
                        specificity = specificity.saturating_add(25);
                    }
                    "theme-light" => {
                        if !is_light {
                            return None;
                        }
                        saw_root_or_theme = true;
                        specificity = specificity.saturating_add(20);
                    }
                    "visual-refresh"
                    | "custom-theme-background"
                    | "app-focused"
                    | "full-motion"
                    | "platform-win"
                    | "platform-osx"
                    | "platform-linux"
                    | "density-default"
                    | "density-cozy"
                    | "density-compact" => {
                        saw_root_or_theme = true;
                        specificity = specificity.saturating_add(12);
                    }
                    c if c.starts_with("appmount_")
                        || c.starts_with("bg_")
                        || c.starts_with("app_")
                        || c == "app" =>
                    {
                        saw_root_or_theme = true;
                        allow_bg = true;
                        specificity = specificity.saturating_add(15);
                    }
                    _ => return None,
                }
                continue;
            }
            if cursor.starts_with('[') {
                let end = cursor.find(']').map_or(cursor.len(), |i| i + 1);
                let attr = &cursor[..end];
                cursor = &cursor[end..];
                if attr.contains("appmount")
                    || attr.contains("class*=\"bg_\"")
                    || attr.contains("class*='bg_'")
                    || attr.contains("class*=\"app_\"")
                    || attr.contains("class*='app_'")
                {
                    saw_root_or_theme = true;
                    allow_bg = true;
                    specificity = specificity.saturating_add(15);
                } else if attr.contains("theme-dark") {
                    if !is_dark_family {
                        return None;
                    }
                    saw_root_or_theme = true;
                    specificity = specificity.saturating_add(20);
                } else if attr.contains("theme-light") {
                    if !is_light {
                        return None;
                    }
                    saw_root_or_theme = true;
                    specificity = specificity.saturating_add(20);
                } else if attr.contains("lang") || attr.contains("data-") {
                    saw_root_or_theme = true;
                    specificity = specificity.saturating_add(5);
                } else {
                    return None;
                }
                continue;
            }
            if let Some(rest) = cursor
                .strip_prefix("::before")
                .or_else(|| cursor.strip_prefix("::after"))
                .or_else(|| cursor.strip_prefix(":before"))
                .or_else(|| cursor.strip_prefix(":after"))
            {
                if seg_has_universal {
                    seg_is_pseudo = true;
                    cursor = rest;
                    continue;
                }
                return None;
            }
            if cursor.starts_with(':') {
                // Unknown pseudo-class like `:hover` -> not a root token scope
                return None;
            }
            return None;
        }
        if seg_has_universal && !seg_is_pseudo {
            allow_universal_radius = true;
        }
    }

    saw_root_or_theme.then_some(ScopeMatch {
        target: scope,
        specificity,
        allow_bg,
        allow_font,
        allow_universal_radius,
        excludes_avatars,
    })
}

fn media_matches(prelude: &str, base_theme: Theme) -> bool {
    let lower = prelude.to_ascii_lowercase();
    if lower.contains("print") && !lower.contains("screen") {
        return false;
    }
    if lower.contains("prefers-color-scheme") {
        if lower.contains("light") {
            return base_theme == Theme::Light;
        }
        if lower.contains("dark") {
            return base_theme != Theme::Light;
        }
    }
    true
}

/// Parses `@container style(--colors: on)`, `@container not style(--colors: off)`,
/// and compound `@container body style(--a: off) and style(--b: on)`.
fn parse_container_style_conds(prelude: &str) -> Option<Vec<ContainerCond>> {
    let trimmed = prelude.trim();
    let mut conds = Vec::new();
    let mut rest = trimmed;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(idx) = lower.find("style(") else {
            break;
        };
        let prefix = lower[..idx].trim();
        let negated = prefix
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|tok| tok == "not");
        let after = &rest[idx + "style(".len()..];
        let close = find_matching_paren(&rest[idx + "style".len()..])? - 1;
        let inside = after[..close].trim();
        let (var_part, val_part) = inside.split_once(':')?;
        let var_name = var_part.trim();
        if !var_name.starts_with("--") {
            return None;
        }
        conds.push(ContainerCond {
            negated,
            var_name: var_name.to_owned(),
            expected: val_part.trim().to_owned(),
        });
        rest = after.get(close + 1..).unwrap_or("");
    }
    (!conds.is_empty()).then_some(conds)
}

fn eval_container_conds(conds: &[ContainerCond], vars: &HashMap<String, String>) -> bool {
    conds.iter().all(|cond| {
        let actual = vars.get(&cond.var_name).map(|s| s.trim()).unwrap_or("");
        let matched = actual.eq_ignore_ascii_case(cond.expected.trim());
        if cond.negated { !matched } else { matched }
    })
}

fn resolve_universal_radius(
    decls: &[UniversalRadiusDecl],
    vars: &HashMap<String, String>,
    base_theme: Theme,
) -> Option<(f32, bool, bool)> {
    let mut best: Option<&UniversalRadiusDecl> = None;
    for item in decls {
        let wins = best.is_none_or(|prev| {
            (item.decl.important, item.decl.specificity, item.decl.order)
                >= (prev.decl.important, prev.decl.specificity, prev.decl.order)
        });
        if wins {
            best = Some(item);
        }
    }
    let item = best?;
    let expanded = expand_var_expr(
        &item.decl.value,
        vars,
        &mut HashMap::new(),
        &mut HashSet::new(),
        base_theme,
    );
    let first = split_top_level(expanded.trim(), ' ').first().copied()?;
    let value = eval_length(first)?;
    Some((value.max(0.), item.decl.important, item.excludes_avatars))
}

fn derive_panel_labels(
    decls: &[LabelDecl],
    vars: &HashMap<String, String>,
    base_theme: Theme,
) -> PanelLabels {
    if decls.is_empty() {
        return PanelLabels::default();
    }
    let mut best: HashMap<(PanelLabelSlot, bool, &str), &RawDecl> = HashMap::new();
    for item in decls {
        let key = (item.slot, item.hover, item.decl.name.as_str());
        let wins = best.get(&key).is_none_or(|prev| {
            (item.decl.important, item.decl.specificity, item.decl.order)
                >= (prev.important, prev.specificity, prev.order)
        });
        if wins {
            best.insert(key, &item.decl);
        }
    }
    let expanded: HashMap<(PanelLabelSlot, bool, String), String> = best
        .into_iter()
        .map(|((slot, hover, name), decl)| {
            let value = expand_var_expr(
                &decl.value,
                vars,
                &mut HashMap::new(),
                &mut HashSet::new(),
                base_theme,
            );
            ((slot, hover, name.to_owned()), value)
        })
        .collect();

    let mut out = PanelLabels::default();
    for slot in [
        PanelLabelSlot::Guilds,
        PanelLabelSlot::SidebarList,
        PanelLabelSlot::Panels,
        PanelLabelSlot::ChatHeader,
        PanelLabelSlot::Messages,
        PanelLabelSlot::Composer,
        PanelLabelSlot::Members,
    ] {
        let get = |hover: bool, prop: &str| {
            expanded
                .get(&(slot, hover, prop.to_owned()))
                .map(String::as_str)
        };
        if get(false, "display").is_some_and(|v| v.trim().eq_ignore_ascii_case("none")) {
            continue;
        }
        let Some(text) = get(false, "content").and_then(parse_css_content) else {
            continue;
        };
        let color = get(false, "color").and_then(parse_color);
        let hover_color = get(true, "color").and_then(parse_color);
        let background = get(false, "background-color").and_then(parse_color);
        let font_size = get(false, "font-size")
            .and_then(eval_length)
            .unwrap_or(14.)
            .clamp(9., 24.);
        let font_weight = get(false, "font-weight").and_then(parse_font_weight);
        let top = get(false, "top")
            .and_then(eval_length)
            .unwrap_or(-10.)
            .clamp(-24., 24.);
        let left = get(false, "left")
            .and_then(eval_length)
            .map(|n| n.clamp(-24., 200.));
        let right = get(false, "right")
            .and_then(eval_length)
            .map(|n| n.clamp(-24., 200.));
        let padding_x = get(false, "padding-left")
            .or_else(|| get(false, "padding-right"))
            .and_then(eval_length)
            .unwrap_or(4.)
            .clamp(0., 16.);
        out.set(
            slot,
            PanelLabel {
                text,
                color,
                hover_color,
                background,
                font_size,
                font_weight,
                top,
                left: if left.is_none() && right.is_none() {
                    Some(8.)
                } else {
                    left
                },
                right,
                padding_x,
            },
        );
    }
    out
}

/// Orders `@font-face` subsets so Basic-Latin-covering faces precede non-Latin subsets
/// (`latin-ext`, `cyrillic`, `greek`, `vietnamese`), upright faces precede italic, and weights
/// closest to 400 come first. Non-Latin subsets are kept so DirectWrite can resolve both ASCII
/// (from the primary Basic Latin face) and other scripts (from their subset faces in the same
/// family).
fn order_font_faces(mut faces: Vec<FontFaceSpec>) -> Vec<FontFaceSpec> {
    faces.sort_by_key(|f| {
        (
            !f.covers_basic_latin,
            f.italic,
            f.weight.abs_diff(400),
            f.weight,
        )
    });
    faces
}

/// Returns true if a CSS `unicode-range` value intersects Basic Latin printable ASCII (`U+0020..=U+007E`).
pub(crate) fn unicode_range_covers_basic_latin(value: &str) -> bool {
    for part in value.split(',') {
        let token = part.trim();
        let Some(rest) = token
            .strip_prefix("U+")
            .or_else(|| token.strip_prefix("u+"))
        else {
            continue;
        };
        let (start, end) = if let Some((a, b)) = rest.split_once('-') {
            let Ok(lo) = u32::from_str_radix(a.trim(), 16) else {
                continue;
            };
            let Ok(hi) = u32::from_str_radix(b.trim(), 16) else {
                continue;
            };
            (lo, hi)
        } else if rest.contains('?') {
            let lo_str: String = rest
                .chars()
                .map(|c| if c == '?' { '0' } else { c })
                .collect();
            let hi_str: String = rest
                .chars()
                .map(|c| if c == '?' { 'F' } else { c })
                .collect();
            let (Ok(lo), Ok(hi)) = (
                u32::from_str_radix(&lo_str, 16),
                u32::from_str_radix(&hi_str, 16),
            ) else {
                continue;
            };
            (lo, hi)
        } else {
            let Ok(cp) = u32::from_str_radix(rest.trim(), 16) else {
                continue;
            };
            (cp, cp)
        };
        if start <= 0x007E && end >= 0x0020 {
            return true;
        }
    }
    false
}

fn apply_decl_cascade(decls: &[RawDecl]) -> HashMap<String, String> {
    let mut best: HashMap<&str, &RawDecl> = HashMap::new();
    for d in decls {
        let replace = match best.get(d.name.as_str()) {
            None => true,
            Some(prev) => {
                (d.scope, d.important, d.specificity, d.order)
                    >= (prev.scope, prev.important, prev.specificity, prev.order)
            }
        };
        if replace {
            best.insert(d.name.as_str(), d);
        }
    }
    best.into_iter()
        .map(|(k, v)| (k.to_owned(), v.value.clone()))
        .collect()
}

fn resolve_all_vars(raw: &HashMap<String, String>, base_theme: Theme) -> HashMap<String, String> {
    let mut resolved = HashMap::with_capacity(raw.len());
    for key in raw.keys() {
        let mut visiting = HashSet::new();
        let val = resolve_var_key(key, raw, &mut resolved, &mut visiting, base_theme);
        resolved.insert(key.clone(), val);
    }
    resolved
}

/// Each panel's winning box properties, `var()` expanded against the theme's variables.
fn panel_props(
    decls: &[PanelDecl],
    vars: &HashMap<String, String>,
    base_theme: Theme,
) -> HashMap<(Panel, String), String> {
    let mut best: HashMap<(Panel, &str), &RawDecl> = HashMap::new();
    for PanelDecl { panel, decl } in decls {
        let key = (*panel, decl.name.as_str());
        let replace = best.get(&key).is_none_or(|prev| {
            (decl.important, decl.specificity, decl.order)
                >= (prev.important, prev.specificity, prev.order)
        });
        if replace {
            best.insert(key, decl);
        }
    }
    best.into_iter()
        .map(|((panel, name), decl)| {
            let value = expand_var_expr(
                &decl.value,
                vars,
                &mut HashMap::new(),
                &mut HashSet::new(),
                base_theme,
            );
            ((panel, name.to_owned()), value)
        })
        .collect()
}

fn resolve_var_key(
    key: &str,
    raw: &HashMap<String, String>,
    cache: &mut HashMap<String, String>,
    visiting: &mut HashSet<String>,
    base_theme: Theme,
) -> String {
    if let Some(hit) = cache.get(key) {
        return hit.clone();
    }
    if !visiting.insert(key.to_owned()) {
        return String::new();
    }
    let result = if let Some(val) = raw.get(key) {
        expand_var_expr(val, raw, cache, visiting, base_theme)
    } else if let Some(packed) = base_theme.get(key) {
        format_packed_rgba(packed)
    } else if let Some(length) = discord_length_default(key) {
        length.to_owned()
    } else {
        String::new()
    };
    visiting.remove(key);
    cache.insert(key.to_owned(), result.clone());
    result
}

/// Expands all `var(--name[, fallback])` calls inside an expression string.
pub fn expand_var_expr(
    expr: &str,
    raw: &HashMap<String, String>,
    cache: &mut HashMap<String, String>,
    visiting: &mut HashSet<String>,
    base_theme: Theme,
) -> String {
    let mut out = String::with_capacity(expr.len());
    let bytes = expr.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if expr
            .get(i..i + 4)
            .is_some_and(|head| head.eq_ignore_ascii_case("var("))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'-')
            && let Some(close_rel) = find_matching_paren(&expr[i + 3..])
        {
            let inner = &expr[i + 4..i + 3 + close_rel];
            let parts = split_top_level(inner, ',');
            let var_name = parts.first().copied().unwrap_or("").trim();
            let fallback = if parts.len() > 1 {
                Some(inner[inner.find(',').unwrap() + 1..].trim())
            } else {
                None
            };
            let replacement = if var_name.starts_with("--") {
                let val = resolve_var_key(var_name, raw, cache, visiting, base_theme);
                if !val.is_empty() {
                    val
                } else if let Some(fb) = fallback {
                    expand_var_expr(fb, raw, cache, visiting, base_theme)
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            out.push_str(&replacement);
            i += 3 + close_rel + 1;
            continue;
        }
        let ch = expr[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn format_packed_rgba(packed: u32) -> String {
    let r = (packed >> 24) & 0xff;
    let g = (packed >> 16) & 0xff;
    let b = (packed >> 8) & 0xff;
    let a = packed & 0xff;
    if a == 0xff {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("rgba({r}, {g}, {b}, {:.3})", a as f32 / 255.0)
    }
}

fn parse_bare_rgb_triplet(s: &str) -> Option<u32> {
    let parts = split_top_level(s.trim(), ',');
    if parts.len() != 3 {
        return None;
    }
    let mut ch = [0u32; 3];
    for (idx, part) in parts.iter().enumerate() {
        let v = part.trim().parse::<f32>().ok()?;
        if !(0.0..=255.0).contains(&v) {
            return None;
        }
        ch[idx] = v.round() as u32;
    }
    Some((ch[0] << 24) | (ch[1] << 16) | (ch[2] << 8) | 0xff)
}

fn is_color_like_var(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("color")
        || l.contains("brand")
        || l.contains("accent")
        || l.contains("background")
        || l.contains("bg-")
        || l.contains("text-")
        || l.contains("border")
}

/// Extracts URL string from `url("...")`, `url('...')`, `url(...)`, or bare `"..."`.
pub fn extract_css_url(input: &str) -> Option<String> {
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    if let Some(pos) = lower.find("url(") {
        let after = &s[pos + 4..];
        let close = after.find(')')?;
        let raw = after[..close]
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim();
        return sanitize_url(raw);
    }
    if s.starts_with('"') || s.starts_with('\'') {
        let q = s.chars().next()?;
        let rest = &s[1..];
        let close = rest.find(q)?;
        return sanitize_url(rest[..close].trim());
    }
    None
}

fn sanitize_url(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("data:") {
        return None;
    }
    Some(raw.to_owned())
}

fn build_font_face(decls: &[(String, String, bool)]) -> Option<FontFaceSpec> {
    let mut family = None;
    let mut url = None;
    let mut weight = 400u16;
    let mut italic = false;
    let mut covers_basic_latin = true;

    for (name, val, _) in decls {
        match name.as_str() {
            "font-family" => {
                let cleaned = val.trim().trim_matches('"').trim_matches('\'').trim();
                if !cleaned.is_empty() {
                    family = Some(cleaned.to_owned());
                }
            }
            "src" => {
                // Prefer woff2, then ttf/otf, else first url(...)
                let mut chosen = None;
                for seg in split_top_level(val, ',') {
                    if let Some(u) = extract_css_url(seg) {
                        let low = seg.to_ascii_lowercase();
                        if low.contains("woff2") || u.to_ascii_lowercase().ends_with(".woff2") {
                            chosen = Some(u);
                            break;
                        }
                        if chosen.is_none() {
                            chosen = Some(u);
                        }
                    }
                }
                url = chosen;
            }
            "font-weight" => {
                if let Some(w) = parse_font_weight(val) {
                    weight = w;
                }
            }
            "font-style" => {
                italic = val.to_ascii_lowercase().contains("italic");
            }
            "unicode-range" => {
                covers_basic_latin = unicode_range_covers_basic_latin(val);
            }
            _ => {}
        }
    }

    Some(FontFaceSpec {
        family: family?,
        url: url?,
        weight,
        italic,
        covers_basic_latin,
    })
}

enum FontFamilyChoice {
    Custom(String),
    BuiltIn,
    Unspecified,
}

fn extract_ui_font(
    vars: &HashMap<String, String>,
    body_props: &HashMap<String, String>,
) -> Option<String> {
    for key in ["--font-primary", "--font", "--font-display", "--main-font"] {
        if let Some(raw) = vars.get(key) {
            match font_family_choice(raw) {
                FontFamilyChoice::Custom(fam) => return Some(fam),
                FontFamilyChoice::BuiltIn => return None,
                FontFamilyChoice::Unspecified => {}
            }
        }
    }
    body_props.get("font-family").and_then(|raw| {
        let expanded = expand_var_expr(
            raw,
            vars,
            &mut HashMap::new(),
            &mut HashSet::new(),
            Theme::Darker,
        );
        first_usable_font_family(&expanded)
    })
}

fn extract_code_font(vars: &HashMap<String, String>) -> Option<String> {
    for key in ["--font-code", "--code-font"] {
        if let Some(raw) = vars.get(key) {
            match font_family_choice(raw) {
                FontFamilyChoice::Custom(fam) => return Some(fam),
                FontFamilyChoice::BuiltIn => return None,
                FontFamilyChoice::Unspecified => {}
            }
        }
    }
    None
}

fn first_usable_font_family(list: &str) -> Option<String> {
    match font_family_choice(list) {
        FontFamilyChoice::Custom(fam) => Some(fam),
        FontFamilyChoice::BuiltIn | FontFamilyChoice::Unspecified => None,
    }
}

fn font_family_choice(list: &str) -> FontFamilyChoice {
    for part in split_top_level(list, ',') {
        let fam = part.trim().trim_matches('"').trim_matches('\'').trim();
        if fam.is_empty() || fam.contains("var(") {
            continue;
        }
        let low = fam.to_ascii_lowercase();
        // When Discord's built-in font appears before any custom family, the theme kept the default.
        if matches!(low.as_str(), "gg sans" | "gg mono" | "gg sans mono") {
            return FontFamilyChoice::BuiltIn;
        }
        if matches!(
            low.as_str(),
            "sans-serif"
                | "serif"
                | "monospace"
                | "system-ui"
                | "ui-sans-serif"
                | "ui-monospace"
                | "inherit"
                | "initial"
                | "unset"
                | "none"
                | "noto sans"
                | "helvetica neue"
                | "helvetica"
                | "arial"
        ) {
            continue;
        }
        return FontFamilyChoice::Custom(fam.to_owned());
    }
    FontFamilyChoice::Unspecified
}

fn extract_background(vars: &HashMap<String, String>, bg_decls: &[RawDecl]) -> ThemeBackground {
    let mut bg = ThemeBackground {
        opacity: 1.0,
        ..Default::default()
    };

    // 1. Check dedicated CSS background variables (ClearVision, FrostedGlass, Translucence, etc.)
    for key in [
        "--background-image",
        "--app-bg",
        "--wallpaper",
        "--bg-image",
        "--backdrop-image",
    ] {
        if let Some(val) = vars.get(key) {
            if let Some(u) = extract_css_url(val) {
                bg.image_url = Some(u);
                break;
            }
            if let Some(grad) = parse_linear_gradient(val) {
                bg.gradient = Some(grad);
                break;
            }
        }
    }

    // 2. Fallback to `body` / `#app-mount` / `.bg_*` `background-image` / `background` rules. These name different
    //    elements, so a `background: transparent` that clears one of them (Midnight's `body, #app-mount, .app_*`)
    //    does not take away the picture another one carries (its `#app-mount .bg_*`): the winner is picked among
    //    the declarations that carry a picture or a gradient.
    if !bg.is_active() {
        let mut best: Option<(&RawDecl, Option<String>, Option<GradientSpec>)> = None;
        for decl in bg_decls {
            let expanded = expand_var_expr(
                &decl.value,
                vars,
                &mut HashMap::new(),
                &mut HashSet::new(),
                Theme::Darker,
            );
            let url = extract_css_url(&expanded);
            let gradient = url
                .is_none()
                .then(|| parse_linear_gradient(&expanded))
                .flatten();
            if url.is_none() && gradient.is_none() {
                continue;
            }
            let wins = best.as_ref().is_none_or(|(prev, ..)| {
                (decl.important, decl.specificity, decl.order)
                    >= (prev.important, prev.specificity, prev.order)
            });
            if wins {
                best = Some((decl, url, gradient));
            }
        }
        if let Some((_, url, gradient)) = best {
            bg.image_url = url;
            bg.gradient = gradient;
        }
    }

    // 3. Blur radius (`--background-blur`, `--bg-blur`, `--backdrop-blur`)
    for key in ["--background-blur", "--bg-blur", "--backdrop-blur"] {
        if let Some(val) = vars.get(key)
            && let Some((px, false)) = eval_numeric(val)
        {
            bg.blur_px = px.clamp(0.0, 40.0);
            break;
        }
    }

    // 4. Shading / dark overlay (`--background-shading`, `--background-overlay`, `--backdrop-overlay`)
    for key in [
        "--background-shading",
        "--background-overlay",
        "--backdrop-overlay",
        "--bg-overlay",
    ] {
        if let Some(val) = vars.get(key) {
            if let Some(c) = parse_color(val) {
                bg.shading = Some(c);
                break;
            }
            if let Some((num, pct)) = eval_numeric(val) {
                let alpha = (if pct { num / 100.0 } else { num }).clamp(0.0, 0.95);
                let a_byte = (alpha * 255.0).round() as u32;
                bg.shading = Some(a_byte); // black with `a_byte` alpha
                break;
            }
        }
    }

    // 5. Background opacity (`--background-opacity`, `--background-brightness`)
    for key in ["--background-opacity", "--background-brightness"] {
        if let Some(val) = vars.get(key)
            && let Some((num, pct)) = eval_numeric(val)
        {
            bg.opacity = (if pct { num / 100.0 } else { num }).clamp(0.05, 1.0);
            break;
        }
    }

    bg
}

/// Parses `linear-gradient([angle | to <dir>,] color [pos], color [pos], ...)`.
pub fn parse_linear_gradient(input: &str) -> Option<GradientSpec> {
    let lower = input.to_ascii_lowercase();
    let idx = lower.find("linear-gradient(")?;
    let after = &input[idx + "linear-gradient(".len()..];
    let close = find_matching_paren(&input[idx + "linear-gradient".len()..])?;
    let inner = &after[..close - 1];
    let parts = split_top_level(inner, ',');
    if parts.len() < 2 {
        return None;
    }

    let first = parts[0].trim().to_ascii_lowercase();
    let (angle_deg, colors) = if let Some(dir) = first.strip_prefix("to ") {
        let angle = match dir.trim() {
            "top" => 0.0,
            "top right" | "right top" => 45.0,
            "right" => 90.0,
            "bottom right" | "right bottom" => 135.0,
            "bottom" => 180.0,
            "bottom left" | "left bottom" => 225.0,
            "left" => 270.0,
            "top left" | "left top" => 315.0,
            _ => return None,
        };
        (angle, &parts[1..])
    } else if first.ends_with("deg") || first.ends_with("rad") || first.ends_with("turn") {
        let (angle, false) = eval_numeric(&first)? else {
            return None;
        };
        if !angle.is_finite() {
            return None;
        }
        (angle, &parts[1..])
    } else {
        (180.0, parts.as_slice())
    };
    if colors.len() < 2 {
        return None;
    }

    // CSS stop fix-up: interpolate each run between the surrounding fixed
    // stops. Invalid colors must not silently change the remaining gradient.
    let mut stops = Vec::with_capacity(colors.len());
    let mut anchor = 0;
    let mut start = 0.0_f32;
    for (i, part) in colors.iter().enumerate() {
        let (color, position) = match crate::color::split_ws_top_level(part).as_slice() {
            [color] => (parse_color(color)?, None),
            [color, position] => {
                let (pos, true) = eval_numeric(position)? else {
                    return None;
                };
                if !pos.is_finite() {
                    return None;
                }
                (parse_color(color)?, Some((pos / 100.).clamp(0., 1.)))
            }
            _ => return None,
        };
        if i == 0 {
            start = position.unwrap_or(0.);
        } else if position.is_some() || i == colors.len() - 1 {
            let end = position.unwrap_or(1.).max(start);
            let step = (end - start) / (i - anchor) as f32;
            for (offset, (_, pos)) in stops[anchor + 1..].iter_mut().enumerate() {
                *pos = start + step * (offset + 1) as f32;
            }
            anchor = i;
            start = end;
        }
        stops.push((color, start));
    }
    Some(GradientSpec { angle_deg, stops })
}

#[cfg(test)]
mod tests {
    use super::{compile_stylesheets, expand_var_expr, extract_imports, parse_linear_gradient};
    use dc_tokens::Theme;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn a_value_with_multibyte_text_next_to_a_var_expands_without_splitting_a_character() {
        let raw = HashMap::from([("--x".to_owned(), "#123456".to_owned())]);
        for expr in ["aé€ var(--x)", "€", "aé€", "ğüş var(--x) çö", "→var(--x)"] {
            let out = expand_var_expr(
                expr,
                &raw,
                &mut HashMap::new(),
                &mut HashSet::new(),
                Theme::Darker,
            );
            assert_eq!(
                out.contains("#123456"),
                expr.contains("var("),
                "{expr} -> {out}"
            );
        }
    }

    #[test]
    fn resolves_midnight_container_style_and_oklch_and_var_chains() {
        let css = r#"
@import url('https://fonts.googleapis.com/css2?family=Figtree:wght@400;600;700&display=swap');
body {
    --font: 'Figtree', sans-serif;
    --code-font: 'JetBrains Mono', monospace;
}
:root {
    --colors: on;
    --bg-4: oklch(19% 0.01 260);
    --bg-3: oklch(22% 0.01 260);
    --accent-2: #89b4fa;
}
@container style(--colors: on) {
    .theme-dark, .visual-refresh {
        --background-base-low: var(--bg-4);
        --background-base-lower: var(--bg-3);
        --background-brand: var(--accent-2);
        --background-mod-subtle: color-mix(in oklab, var(--accent-2) 15%, transparent);
    }
}
@container style(--colors: off) {
    :root {
        --background-brand: #ff0000 !important;
    }
}
"#;
        let imports = extract_imports(css);
        assert_eq!(imports.len(), 1);
        assert!(imports[0].contains("Figtree"));

        let resolved = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(resolved.ui_font.as_deref(), Some("Figtree"));
        assert_eq!(resolved.code_font.as_deref(), Some("JetBrains Mono"));
        assert_eq!(
            resolved.tokens.get("--background-brand"),
            Some(&0x89b4_faff)
        );
        assert!(resolved.tokens.contains_key("--background-base-low"));
        assert!(resolved.tokens.contains_key("--background-mod-subtle"));
        assert_eq!(resolved.tokens["--background-mod-subtle"] & 0xff, 38);
    }

    #[test]
    fn a_spoiler_reads_its_color_where_discord_does() {
        const HIDDEN: &str = "--spoiler-hidden-background";
        const HOVER: &str = "--spoiler-hidden-background-hover";
        let spoiler = |css: &str| {
            let tokens = compile_stylesheets(&[css], Theme::Darker).tokens;
            (tokens.get(HIDDEN).copied(), tokens.get(HOVER).copied())
        };
        // Midnight's own rule, with its placeholder colors.
        let midnight = ":root { --colors: on; }
            @container root style(--colors: on) {
                body, .theme-dark:not(.custom-user-profile-theme) {
                    --spoiler-hidden-background: yellow;
                    --spoiler-hidden-background-hover: lime;
                    --text-muted: #123456;
                }
            }";
        assert_eq!(spoiler(midnight), (None, None));
        let tokens = compile_stylesheets(&[midnight], Theme::Darker).tokens;
        assert_eq!(tokens.get("--text-muted"), Some(&0x123456ff));
        assert_eq!(
            spoiler("body { --spoiler-hidden-background: yellow; }"),
            (None, None)
        );
        for root in [":root", "html", ".theme-dark"] {
            let css = format!("{root} {{ --c: #565f89; --spoiler-hidden-background: var(--c); }}");
            assert_eq!(spoiler(&css), (Some(0x565f89ff), None), "{root}");
        }
        // The painted variable itself works anywhere and wins.
        assert_eq!(
            spoiler(
                ":root { --spoiler-hidden-background: #565f89; }
                 body { --__spoiler-background-color--hidden: #394b70; }"
            ),
            (Some(0x394b70ff), None)
        );
    }

    #[test]
    fn respects_theme_polarity_and_important_precedence() {
        let css = r#"
.theme-dark { --text-default: #cdd6f4; }
.theme-light { --text-default: #4c4f69; }
:root { --brand-500: #cba6f7 !important; }
.theme-dark { --brand-500: #111111; }
"#;
        let dark = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(dark.tokens.get("--text-default"), Some(&0xcdd6_f4ff));
        assert_eq!(dark.tokens.get("--brand-500"), Some(&0xcba6_f7ff));

        let light = compile_stylesheets(&[css], Theme::Light);
        assert_eq!(light.tokens.get("--text-default"), Some(&0x4c4f_69ff));
    }

    #[test]
    fn matches_commented_and_not_profile_selectors_from_midnight_and_catppuccin() {
        let css = r#"
/* animations.css */ body, .theme-dark:not(.custom-user-profile-theme) {
    --background-base-low: #1e1e2e;
}
.visual-refresh.theme-dark, .visual-refresh .theme-dark {
    --text-default: #cdd6f4;
}
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(res.tokens.get("--background-base-low"), Some(&0x1e1e_2eff));
        assert_eq!(res.tokens.get("--text-default"), Some(&0xcdd6_f4ff));
    }

    #[test]
    fn extracts_clearvision_background_and_gradient_and_font_face() {
        let css = r#"
@font-face {
    font-family: 'InterCustom';
    font-weight: 600;
    font-style: normal;
    src: url('https://cdn.example.com/inter.woff2') format('woff2');
}
:root {
    --background-image: url('https://example.com/wallpaper.png');
    --background-blur: 6px;
    --background-shading: rgba(10, 12, 18, 0.65);
    --main-color: #2780e6;
}
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(
            res.background.image_url.as_deref(),
            Some("https://example.com/wallpaper.png")
        );
        assert!((res.background.blur_px - 6.0).abs() < 1e-4);
        assert_eq!(res.background.shading, Some(0x0a0c_12a6));
        assert_eq!(res.tokens.get("--brand-500"), Some(&0x2780_e6ff));
        assert_eq!(res.font_faces.len(), 1);
        assert_eq!(res.font_faces[0].family, "InterCustom");
        assert_eq!(res.font_faces[0].weight, 600);

        let grad =
            parse_linear_gradient("linear-gradient(135deg, #1e1e2e 0%, #313244 100%)").unwrap();
        assert_eq!(grad.angle_deg, 135.0);
        assert_eq!(grad.stops.len(), 2);
    }

    #[test]
    #[ignore = "reads real theme CSS files from DC_THEMES_QA_DIR when manually run"]
    fn qa_real_world_themes_report() {
        let dir = std::env::var("DC_THEMES_QA_DIR").expect("DC_THEMES_QA_DIR");
        let p = std::path::Path::new(&dir);
        let cat = std::fs::read_to_string(p.join("catppuccin_mocha.css")).unwrap();
        let cat_res = compile_stylesheets(&[&cat], Theme::Darker);
        println!(
            "Catppuccin Mocha: tokens={}, vars={}, bg_low={:08x?}, brand={:08x?}, text={:08x?}",
            cat_res.tokens.len(),
            cat_res.vars.len(),
            cat_res.tokens.get("--background-base-low"),
            cat_res.tokens.get("--brand-500"),
            cat_res.tokens.get("--text-default"),
        );

        let mid_base = std::fs::read_to_string(p.join("midnight_base.css")).unwrap();
        let mid_theme = std::fs::read_to_string(p.join("midnight_theme.css")).unwrap();
        let mid_res = compile_stylesheets(&[&mid_base, &mid_theme], Theme::Darker);
        println!(
            "Midnight: tokens={}, vars={}, ui_font={:?}, bg_low={:08x?}, brand={:08x?}, text={:08x?}",
            mid_res.tokens.len(),
            mid_res.vars.len(),
            mid_res.ui_font,
            mid_res.tokens.get("--background-base-low"),
            mid_res.tokens.get("--background-brand"),
            mid_res.tokens.get("--text-default"),
        );

        let cv_base = std::fs::read_to_string(p.join("clearvision_base.css")).unwrap();
        let cv_theme = std::fs::read_to_string(p.join("clearvision_theme.css")).unwrap();
        let cv_res = compile_stylesheets(&[&cv_base, &cv_theme], Theme::Darker);
        println!(
            "ClearVision v7: tokens={}, vars={}, ui_font={:?}, bg_img={:?}, blur={}, shading={:08x?}, brand={:08x?}",
            cv_res.tokens.len(),
            cv_res.vars.len(),
            cv_res.ui_font,
            cv_res.background.image_url,
            cv_res.background.blur_px,
            cv_res.background.shading,
            cv_res.tokens.get("--brand-500"),
        );
    }

    #[test]
    fn separated_input_reads_the_border_from_the_message_list() {
        let css = r#"
            body { --custom-chatbar: separated; }
            @container body style(--custom-chatbar: separated) {
                .chatContent_z_gUBg { border-radius: 0; border: none; }
                .messagesWrapper_8AE1Qq {
                    border-radius: 13px;
                    border: 1px solid #224466;
                    background-color: #112233;
                }
            }
        "#;
        let layout = compile_stylesheets(&[PANELS_CSS, css], Theme::Darker)
            .layout
            .unwrap();
        assert_eq!(layout.radius, 13.);
        assert_eq!(layout.border_width, 1.);
        assert_eq!(layout.border_color, Some(0x224466ff));
        assert_eq!(layout.background, Some(0x112233ff));
        let normal = "body { --custom-chatbar: off; }";
        let layout = compile_stylesheets(&[PANELS_CSS, css, normal], Theme::Darker)
            .layout
            .unwrap();
        assert_eq!(layout.radius, 16.);
        assert_eq!(layout.border_width, 2.);
    }

    #[test]
    fn gradients_keep_explicit_stops_and_distribute_runs_between_them() {
        let grad = parse_linear_gradient(
            "linear-gradient(100grad, #f00 40%, #0f0, #00f 80%, transparent)",
        )
        .unwrap();
        assert_eq!(grad.angle_deg, 90.);
        assert_eq!(
            grad.stops,
            [
                (0xff0000ff, 0.4),
                (0x00ff00ff, 0.6),
                (0x0000ffff, 0.8),
                (0, 1.)
            ]
        );
        let fade = parse_linear_gradient(
            "linear-gradient(to right, color-mix(in hsl, #00ff00, transparent 90%) calc(20% + 20%), transparent)",
        ).unwrap();
        assert_eq!(fade.stops, [(0x00ff001a, 0.4), (0, 1.)]);
        let reversed = parse_linear_gradient("linear-gradient(red 80%, blue 50%)").unwrap();
        assert_eq!(reversed.stops[1].1, 0.8);
    }

    #[test]
    fn invalid_gradients_do_not_silently_change_direction_or_drop_stops() {
        for input in [
            "linear-gradient(NaNdeg, red, #345)",
            "linear-gradient(to nowhere, red, blue)",
            "linear-gradient(90deg, red, invalid, blue)",
            "linear-gradient(red NaN%, blue)",
            "linear-gradient(to right, red, blue,)",
        ] {
            assert!(parse_linear_gradient(input).is_none(), "{input}");
        }
    }

    #[test]
    fn image_only_home_tile_does_not_become_a_wallpaper() {
        let options = r#"body {
            --custom-dms-icon: hide;
            --custom-dms-background: image;
            --art: url('https://example.org/icon.png');
            --dms-background-image-url: var(--art);
            --dms-background-image-size: contain;
        }"#;
        let theme = compile_stylesheets(&[PANELS_CSS, options], Theme::Darker);
        assert_eq!(
            theme.layout.unwrap().shell.home_icon,
            crate::layout::HomeIcon::ImageOnly
        );
        assert_eq!(
            theme.home_fill,
            Some(super::HomeFill::Image {
                url: "https://example.org/icon.png".to_owned(),
                contain: true,
            })
        );
        assert!(!theme.background.is_active());
        assert!(
            compile_stylesheets(&[options], Theme::Darker)
                .home_fill
                .is_none()
        );
        let hide = "body { --custom-dms-background: off; }";
        let theme = compile_stylesheets(&[PANELS_CSS, options, hide], Theme::Darker);
        assert_eq!(
            theme.layout.unwrap().shell.home_icon,
            crate::layout::HomeIcon::Hidden
        );
        assert!(theme.home_fill.is_none());
    }

    #[test]
    fn highlighted_edges_follow_the_matching_theme_scope_and_cascade() {
        let options = r#"
            :root { --colors: on; --accent-2: #ef9896; --text-2: #e1def5; }
            @container root style(--colors: on) {
                .other, .mentioned_SY_P2T:before { background-color: var(--accent-2) !important; }
                .replying_SY_P2T::before { background-color: var(--text-2); }
            }
            .mentioned_SY_P2T::before { background-color: red; }
            .other .replying_SY_P2T::before { background-color: red; }
        "#;
        let shell = compile_stylesheets(&[PANELS_CSS, options], Theme::Darker)
            .layout
            .unwrap()
            .shell;
        assert_eq!(shell.mention_edge, Some(0xef9896ff));
        assert_eq!(shell.reply_edge, Some(0xe1def5ff));
        let disabled = ":root { --colors: off; }";
        let shell = compile_stylesheets(&[PANELS_CSS, options, disabled], Theme::Darker)
            .layout
            .unwrap()
            .shell;
        assert_eq!(shell.mention_edge, Some(0xff0000ff));
        assert_eq!(shell.reply_edge, None);
    }

    #[test]
    fn only_explicit_standard_and_bundled_dm_icons_get_tints() {
        let theme = r#"body {
            --custom-dms-icon: off;
            --accent: #334455;
            --dms-icon-color-before: var(--accent);
            --dms-icon-color-after: #fed;
        }"#;
        let shell = |extra: &str| {
            compile_stylesheets(&[PANELS_CSS, theme, extra], Theme::Darker)
                .layout
                .unwrap()
                .shell
        };
        let normal = shell("");
        assert_eq!(normal.home_color, Some(0x334455ff));
        assert_eq!(normal.home_selected, Some(0xffeeddff));
        let unsupported =
            shell("body { --custom-dms-icon: custom; --dms-icon-svg-url: url(other.svg); }");
        assert_eq!(unsupported.home_icon, crate::layout::HomeIcon::Standard);
        assert_eq!(
            (unsupported.home_color, unsupported.home_selected),
            (None, None)
        );
    }

    #[test]
    fn an_explicit_body_variable_takes_precedence_over_an_inherited_root_value() {
        let preset = ":root { --border-hover: #333 !important; --gap: 14px; }";
        let body = "body { --border-hover: #ff1155; --gap: 8px; }";
        let parse = |extra: &str| {
            compile_stylesheets(&[PANELS_CSS, body, preset, extra], Theme::Darker)
                .layout
                .unwrap()
        };
        let layout = parse("");
        assert_eq!(layout.gap, 8.);
        assert_eq!(layout.shell.border_hover, Some(0xff1155ff));
        assert_eq!(
            parse("body.theme-dark {--border-hover:#123;} body {--border-hover:#abc;}")
                .shell
                .border_hover,
            Some(0x112233ff)
        );
        assert_eq!(
            parse("body.theme-dark {--border-hover:#123;} body {--border-hover:#abc!important;}")
                .shell
                .border_hover,
            Some(0xaabbccff)
        );
        assert_eq!(
            parse("body {--border-hover:#123!important;} #app-mount {--border-hover:#def;}")
                .shell
                .border_hover,
            Some(0xddeeffff)
        );
        assert_eq!(
            parse(":root,body {--border-hover:#123;} body {--border-hover:#abc;}")
                .shell
                .border_hover,
            Some(0xaabbccff)
        );
    }

    #[test]
    fn rows_follow_scoped_hover_margins_and_the_animation_setting() {
        let rules = r#"
        body {
            --animations: on;
            --list-item-transition: .18s ease-in;
            --border-hover-transition: 120ms linear;
            --edge: #abc;
            --border-hover: var(--edge);
        }
        @container body style(--animations: on) {
            .wrapper_TNyK-N:hover .link_TNyK-N,
            .side_6zZYhF .item_6zZYhF:hover { margin-left: var(--gap); }
            .container_J1Adu_:hover, .channel_zln_tS:hover { margin-left: 18px; }
            .unread_TNyK-N { margin-left: -4px; }
            .wrapper_TNyK-N:hover .unread_TNyK-N { margin-left: 4px; }
            .typeThread_TNyK-N .unread_TNyK-N { margin-left: -8px; }
            .wrapper_TNyK-N.typeThread_TNyK-N:hover .unread_TNyK-N { margin-left: 0px; }
        }
        .unrelated .wrapper_TNyK-N:hover .link_TNyK-N { margin-left: 30px !important; }
        .other .channel_zln_tS:hover { margin-left: 25px; }
        "#;
        let load = |extra: &str| {
            compile_stylesheets(&[PANELS_CSS, rules, extra], Theme::Darker)
                .layout
                .unwrap()
                .shell
        };
        let enabled = load("");
        assert_eq!(enabled.border_hover, Some(0xaabbccff));
        assert_eq!(enabled.border_transition.ms, 120.);
        let hover = enabled.list_hover.unwrap();
        assert_eq!(hover.transition.ms, 180.);
        assert_eq!(hover.channel, Some(10.));
        assert_eq!(hover.setting, Some(10.));
        assert_eq!(hover.member, Some(18.));
        assert_eq!(hover.dm, Some(18.));
        assert_eq!(hover.unread, Some([-4., 4.]));
        assert_eq!(hover.thread_unread, Some([-8., 0.]));
        assert!(load("body { --animations: off; }").list_hover.is_none());
        assert_eq!(
            load(".channel_zln_tS:hover { margin-left: 20px; }")
                .list_hover
                .unwrap()
                .dm,
            Some(20.)
        );
        assert!(
            compile_stylesheets(&[rules], Theme::Darker)
                .layout
                .is_none()
        );
    }

    #[test]
    fn plugin_switches_need_both_active_track_and_thumb_rules() {
        let css = r#"
        :root { --colors: on; --accent-2: #ffaacc; }
        @container root style(--colors: on) {
            .vc-switch-container { background-color: #333 !important; }
            .vc-switch-container.vc-switch-checked { background-color: var(--accent-2) !important; }
            .vc-switch-container .vc-switch-slider > svg > path { fill: #555; }
            .vc-switch-container .vc-switch-slider rect[fill='white'] { fill: #ddd; }
            .vc-switch-container.vc-switch-checked .vc-switch-slider rect[fill="white"] { fill: #111; }
        }
        "#;
        let palette = |extra: &str| {
            compile_stylesheets(&[PANELS_CSS, css, extra], Theme::Darker)
                .layout
                .unwrap()
                .shell
                .plugin_switch
        };
        let switch = palette("").unwrap();
        assert_eq!(switch.track, [0x333333ff, 0xffaaccff]);
        assert_eq!(switch.thumb, [0xddddddff, 0x111111ff]);
        assert!(palette(":root { --colors: off; }").is_none());
        let one_rule = ".vc-switch-container { background-color: #333; }";
        assert!(
            compile_stylesheets(&[PANELS_CSS, one_rule], Theme::Darker)
                .layout
                .unwrap()
                .shell
                .plugin_switch
                .is_none()
        );
    }

    #[test]
    fn panel_blur_uses_only_selected_popups_and_preserves_the_alpha() {
        let rules = r#"
        body { --panel-blur:on; --blur-amount:12px; --bg-floating:#12345688; }
        @container body style(--panel-blur: on) {
            .menu_M3qk4j, .tooltip_3_v8qp, .contentWrapper_58b0l2, .autocomplete_rg6La1,
            .messagesPopoutWrap_6bgemo, .container_cbVzxY, .popover_DpHsW6.popover_DpHsW6 { background:var(--bg-floating); }
            .menu_M3qk4j { background-color:#18233088; }
            .other .tooltip_3_v8qp { background:#999 !important; }
        }
        .embedFull_XyW1ZT { border-radius: var(--radius-md); }
        "#;
        let load = |extra: &str| {
            compile_stylesheets(&[PANELS_CSS, rules, extra], Theme::Darker)
                .layout
                .unwrap()
                .shell
        };
        let shell = load("");
        let surfaces = shell.popups.unwrap();
        assert_eq!(surfaces.blur_px, 12.);
        assert_eq!(surfaces.menu, Some(0x18233088));
        for actual in [
            surfaces.picker,
            surfaces.tooltip,
            surfaces.autocomplete,
            surfaces.inbox,
            surfaces.toolbar,
            surfaces.suggestions,
        ] {
            assert_eq!(actual, Some(0x12345688));
        }
        assert_eq!(shell.embed_radius, Some(12.));
        assert!(load("body { --panel-blur:off; }").popups.is_none());
        assert_eq!(
            load("body { --blur-amount:10000px; }")
                .popups
                .unwrap()
                .blur_px,
            64.
        );
        assert_eq!(
            load("body { --blur-amount:0px; }").popups.unwrap().blur_px,
            0.
        );
        assert_eq!(
            load(".menu_M3qk4j { background: #111 !important; }")
                .popups
                .unwrap()
                .menu,
            Some(0x111111ff)
        );
        assert!(
            compile_stylesheets(&[rules], Theme::Darker)
                .layout
                .is_none()
        );
    }

    #[test]
    fn the_selector_sample_never_splits_a_multibyte_name() {
        let sheet = format!(".{}üğüşiçö {{ margin-left: 18px; }}", "a".repeat(67));
        let parsed = compile_stylesheets(&[&sheet], Theme::Darker);
        assert!(parsed.diagnostics.unsupported_samples[0].ends_with("..."));
    }

    #[test]
    fn panel_title_and_divider_options_use_resolved_values_and_safe_defaults() {
        use crate::layout::TitlePosition;

        let options = r#"
            body {
                --location: left;
                --top-bar-button-position: off;
                --top-bar-title-position: var(--location);
                --subtle-top-bar-title: on;
                --divider-thickness: calc(var(--gap) - 6px);
            }
        "#;
        let shell = |css: &str| {
            compile_stylesheets(&[PANELS_CSS, options, css], Theme::Darker)
                .layout
                .unwrap()
                .shell
        };
        let left = shell("");
        assert!(!left.chat_header_bar);
        assert_eq!(left.title_position, TitlePosition::Left);
        assert!(left.subtle_title);
        assert_eq!(left.divider_thickness, Some(4.));
        let hidden = shell("body { --top-bar-title-position: hide; --divider-thickness: 100px; }");
        assert_eq!(hidden.title_position, TitlePosition::Hidden);
        assert_eq!(hidden.divider_thickness, Some(8.));
        let reset = shell(
            "body { --top-bar-title-position: off; --subtle-top-bar-title: off; --divider-thickness: 50%; }",
        );
        assert_eq!(reset.title_position, TitlePosition::Center);
        assert!(!reset.subtle_title);
        assert_eq!(reset.divider_thickness, None);
        assert!(
            compile_stylesheets(&[options], Theme::Darker)
                .layout
                .is_none()
        );
    }

    #[test]
    fn panel_options_follow_the_cascade_and_ignore_unknown_masks() {
        let options = r#"
            body {
                --custom-window-controls: on;
                --window-control-size: 14px;
                --idle: #ffaa00;
                --online: #00dd44;
                --dnd: #cc3344;
                --top-bar-height: var(--gap);
                --top-bar-button-position: titlebar;
                --custom-chatbar: separated;
                --chatbar-height: 47px;
                --custom-dms-icon: custom;
                --dms-icon-svg-url: url('https://refact0r.github.io/midnight-discord/assets/Font_Awesome_5_solid_moon.svg');
                --dms-icon-svg-size: 90%;
                --dms-icon-color-before: var(--online);
            }
        "#;
        let resolved = compile_stylesheets(&[PANELS_CSS, options], Theme::Darker);
        let shell = resolved.layout.unwrap().shell;
        assert!(shell.chat_header_bar);
        assert_eq!(shell.top_gap, Some(10.));
        assert_eq!(shell.control_size, Some(14.));
        assert_eq!(
            shell.control_colors,
            [Some(0xffaa00ff), Some(0x00dd44ff), Some(0xcc3344ff)]
        );
        assert_eq!(shell.home_icon, crate::layout::HomeIcon::Moon);
        assert_eq!(shell.home_color, Some(0x00dd44ff));
        assert!((shell.home_size.unwrap() - 23.4).abs() < 0.01);
        assert!(shell.separate_input);
        assert_eq!(shell.input_height, Some(47.));
        let override_css = r#"body {
            --custom-window-controls: off;
            --custom-chatbar: off;
            --chatbar-height: 4000px;
            --dms-icon-svg-url: url(unknown.svg);
            --top-bar-button-position: off;
        }"#;
        let resolved = compile_stylesheets(&[PANELS_CSS, options, override_css], Theme::Darker);
        let shell = resolved.layout.unwrap().shell;
        assert!(!shell.chat_header_bar && !shell.separate_input);
        assert!(shell.control_size.is_none());
        assert_eq!(shell.input_height, Some(80.));
        assert_eq!(shell.home_icon, crate::layout::HomeIcon::Standard);
        assert!(
            compile_stylesheets(&[options], Theme::Darker)
                .layout
                .is_none()
        );
    }

    /// The floating-panel pattern of Midnight's `main.css` and `user-panel.css`: a panel rule listing the main
    /// window's boxes among other selectors, margins in `var(--gap)`, a toggle declared with `@property`.
    const PANELS_CSS: &str = r#"
@property --small-user-panel { syntax: 'off | on'; inherits: false; initial-value: off; }
body {
    --gap: 10px;
    --border-thickness: 2px;
    --border-subtle: #ff0000;
}
.container_rhYbEd > .toolbar_rhYbEd,
.guilds_pog62O,
.sidebarList_pog62O,
.chatContent_z_gUBg,
.container_86es0b {
    background-color: var(--background-base-lower);
    border-radius: var(--radius-lg);
    border: var(--border-thickness) solid var(--border-subtle);
    &:hover { border-color: #00ff00; }
}
.guilds_pog62O:hover { margin-right: 99px; }
.sidebar_pog62O { margin: 0 var(--gap) var(--gap) var(--gap); }
.guilds_pog62O {
    margin-bottom: calc(var(--custom-app-panels-height, 0) + var(--gap));
    margin-right: var(--gap);
}
.container_86es0b { margin-left: var(--gap); }
@container body style(--small-user-panel: on) {
    .guilds_pog62O { margin-bottom: 0; }
}
"#;

    #[test]
    fn panel_rules_give_the_floating_layout() {
        let res = compile_stylesheets(&[PANELS_CSS], Theme::Darker);
        let layout = res.layout.expect("layout");
        assert_eq!(layout.gap, 10.);
        // `--radius-lg` is the official client's 16px when the theme leaves it alone.
        assert_eq!(layout.radius, 16.);
        assert_eq!(layout.border_width, 2.);
        assert_eq!(layout.border_color, Some(0xff00_00ff));
        assert_eq!(
            layout.background,
            Some(Theme::Darker.color("--background-base-lower"))
        );
        // `@property`'s `off` keeps the server list above the user panel.
        assert!(!layout.rail_full_height);

        let small = format!("{PANELS_CSS}\nbody {{ --small-user-panel: on; }}");
        let res = compile_stylesheets(&[&small], Theme::Darker);
        assert!(res.layout.expect("layout").rail_full_height);
    }

    #[test]
    fn no_layout_without_space_between_panels() {
        assert_eq!(compile_stylesheets(&[], Theme::Darker).layout, None);
        let css = r#"
.chatContent_z_gUBg { border-radius: 8px; border: 1px solid red; }
.guilds_pog62O.extra_x { margin-right: 12px; }
.wrapper .guilds_pog62O { margin-right: 12px; }
.guilds_pog62O + div { margin-right: 12px; }
"#;
        assert_eq!(compile_stylesheets(&[css], Theme::Darker).layout, None);
        let scoped = "#app-mount .theme-dark .guilds_pog62O { margin-right: var(--space-8); }";
        assert_eq!(
            compile_stylesheets(&[scoped], Theme::Darker)
                .layout
                .map(|l| l.gap),
            Some(8.)
        );
    }

    #[test]
    fn property_initial_value_switches_container_blocks() {
        let css = r#"
@property --colors { syntax: 'off | on'; inherits: false; initial-value: on; }
@container root style(--colors: on) {
    .theme-dark { --background-brand: #123456; }
}
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(res.tokens.get("--background-brand"), Some(&0x1234_56ff));
        let off = format!("{css}\n:root {{ --colors: off; }}");
        let res = compile_stylesheets(&[&off], Theme::Darker);
        assert_ne!(res.tokens.get("--background-brand"), Some(&0x1234_56ff));
    }

    #[test]
    fn a_transparent_root_background_does_not_hide_the_wallpaper_layer() {
        // Midnight's `background-image.css` and the end of its `main.css`.
        let css = r#"
body { --background-image: on; --background-image-url: url('https://example.com/iceland.jpg'); }
@container body style(--background-image: on) {
    #app-mount .bg_Fd0FEH { background: var(--background-image-url); background-size: cover; }
}
.app_QbT-Jy, #app-mount, body { background: transparent !important; }
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(
            res.background.image_url.as_deref(),
            Some("https://example.com/iceland.jpg")
        );
        let off = css.replacen("--background-image: on", "--background-image: off", 1);
        assert!(
            !compile_stylesheets(&[&off], Theme::Darker)
                .background
                .is_active()
        );
    }

    #[test]
    fn universal_selectors_set_window_vars_with_css_precedence() {
        let css = r#"
:root { --radius-lg: 16px; --radius-sm: 8px; --radius-xs: 4px; }
html { --radius-xs: 2px !important; }
body { --radius-sm: 10px; }
*::before, *::after { --custom-pseudo: 7px; }
*:not(.wrapper_XpIUHy) {
    --radius-lg: 0px !important;
    --radius-sm: 0px;
}
* { --radius-lg: 12px; }
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        // `!important` on `*:not(...)` beats later non-important `*`.
        assert_eq!(res.vars.get("--radius-lg").map(String::as_str), Some("0px"));
        // Universal selector beats `body` and `:root`.
        assert_eq!(res.vars.get("--radius-sm").map(String::as_str), Some("0px"));
        // `html` `!important` beats `:root` non-important on root scope.
        assert_eq!(res.vars.get("--radius-xs").map(String::as_str), Some("2px"));
        // `*::before, *::after` custom properties are preserved.
        assert_eq!(
            res.vars.get("--custom-pseudo").map(String::as_str),
            Some("7px")
        );
    }

    #[test]
    fn compound_container_style_and_unrounding_respects_round_pfp_toggle() {
        let base = r#"
body {
    --gap: 12px;
    --unrounding: on;
    --round-pfp: off;
}
.guilds_pog62O { margin-right: var(--gap); border-radius: var(--radius-lg); }
@container body style(--unrounding: on) {
    *::before, *::after, *:not(.wrapper_XpIUHy):not(.avatar_2i8Bfm) {
        border-radius: 0 !important;
        --radius-xs: 0px !important;
        --radius-sm: 0px !important;
        --radius-md: 0px !important;
        --radius-lg: 0px !important;
        --radius-round: 0px !important;
    }
    .svg_hqZPsU > mask { display: none; }
}
@container body style(--round-pfp: off) and style(--unrounding: on) {
    .wrapper_XpIUHy > svg > foreignObject { mask: none !important; }
    .avatar_2i8Bfm { border-radius: 0 !important; }
    .svg_XpIUHy > rect { display: none; }
}
"#;
        let square = compile_stylesheets(&[base], Theme::Darker);
        assert_eq!(square.layout.unwrap().radius, 0.);
        assert_eq!(square.radii.xs, Some(0.));
        assert_eq!(square.radii.sm, Some(0.));
        assert_eq!(square.radii.md, Some(0.));
        assert_eq!(square.radii.lg, Some(0.));
        assert_eq!(square.radii.avatar, Some(0.));
        assert_eq!(square.radii.rail_icon, Some(0.));
        assert!(square.radii.square_status);

        // Switching `--round-pfp: on` keeps panels/rail square but leaves avatars & status round.
        let round_pfp = compile_stylesheets(&[base, "body { --round-pfp: on; }"], Theme::Darker);
        assert_eq!(round_pfp.layout.unwrap().radius, 0.);
        assert_eq!(round_pfp.radii.rail_icon, Some(0.));
        assert_eq!(round_pfp.radii.avatar, None);
        assert!(!round_pfp.radii.square_status);
    }

    #[test]
    fn font_face_orders_basic_latin_before_non_latin_subsets_and_reads_body_weight() {
        let css = r#"
@font-face {
    font-family: 'Test Mono';
    font-style: normal;
    font-weight: 400;
    src: url('https://example.com/cyrillic.woff2') format('woff2');
    unicode-range: U+0301, U+0400-045F;
}
@font-face {
    font-family: 'Test Mono';
    font-style: normal;
    font-weight: 400;
    src: url('https://example.com/latin-ext.woff2') format('woff2');
    unicode-range: U+0100-02BA, U+20AC;
}
@font-face {
    font-family: 'Test Mono';
    font-style: normal;
    font-weight: 400;
    src: url('https://example.com/latin.woff2') format('woff2');
    unicode-range: U+0000-00FF, U+0131;
}
body {
    --font: 'Test Mono';
    font-weight: 300;
}
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        assert_eq!(res.ui_font.as_deref(), Some("Test Mono"));
        assert_eq!(res.ui_font_weight, Some(300));
        let urls: Vec<&str> = res.font_faces.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/latin.woff2",
                "https://example.com/cyrillic.woff2",
                "https://example.com/latin-ext.woff2",
            ]
        );
        assert!(res.font_faces[0].covers_basic_latin);
        assert!(!res.font_faces[1].covers_basic_latin);
        assert!(!res.font_faces[2].covers_basic_latin);
    }

    #[test]
    fn builtin_discord_font_before_fallbacks_keeps_builtin_ui_and_code_fonts() {
        // Midnight-style empty `--code-font: ''` falls through to `'gg mono'` before fallbacks.
        let midnight = r#"
body {
    --font: 'figtree';
    --code-font: '';
    --font-primary: var(--font), 'gg sans', 'Noto Sans', 'Helvetica Neue', Helvetica, Arial, sans-serif;
    --font-display: var(--font), 'gg sans', 'Noto Sans', 'Helvetica Neue', Helvetica, Arial, sans-serif;
    --font-code: var(--code-font), 'gg mono', 'Source Code Pro', Consolas, Monaco, monospace;
}
"#;
        let res = compile_stylesheets(&[midnight], Theme::Darker);
        assert_eq!(res.ui_font.as_deref(), Some("figtree"));
        assert_eq!(res.code_font, None);

        // Same rule for UI font: empty `--font: ''` hits `'gg sans'` before any fallback family.
        let default_ui = r#"
body {
    --font: '';
    --font-primary: var(--font), 'gg sans', 'Inter', sans-serif;
    --font-display: 'Playfair Display', 'gg sans', sans-serif;
}
"#;
        let res = compile_stylesheets(&[default_ui], Theme::Darker);
        assert_eq!(res.ui_font, None);

        // A custom font placed before `'gg mono'` / `'gg sans'` still overrides the built-in font.
        let custom = r#"
body {
    --font-primary: 'DM Mono', 'gg sans', sans-serif;
    --font-code: Consolas, 'gg mono', 'Source Code Pro', monospace;
}
"#;
        let res = compile_stylesheets(&[custom], Theme::Darker);
        assert_eq!(res.ui_font.as_deref(), Some("DM Mono"));
        assert_eq!(res.code_font.as_deref(), Some("Consolas"));
    }

    #[test]
    fn rail_width_scroller_padding_and_panel_labels_are_extracted() {
        let css = r#"
:root { --custom-guild-list-padding: 12px; }
body {
    --gap: 12px;
    --border-thickness: 2px;
    --custom-guild-list-width: calc(var(--guildbar-avatar-size) + var(--custom-guild-list-padding) * 2 + var(--border-thickness) * 2);
    --panel-labels: on;
    --label-color: #999999;
    --label-hover-color: #cc88ff;
    --label-font-weight: 500;
    --background-base-low: #141414;
}
.guilds_pog62O { margin-right: var(--gap); }
.scroller_5dqHTG {
    padding-top: var(--custom-guild-list-padding) !important;
    padding-bottom: var(--custom-guild-list-padding);
}
@container body style(--panel-labels: on) {
    .guilds_pog62O,
    .sidebarList_pog62O,
    .subtitleContainer_z_gUBg,
    .messagesWrapper_8AE1Qq,
    .channelTextArea_z_gUBg,
    .container_86es0b,
    .panels_pog62O {
        &::after {
            display: block;
            color: var(--label-color);
            font-weight: var(--label-font-weight);
            top: -10px;
            left: 8px;
            background-color: var(--background-base-low);
            padding: 0 4px;
            font-size: 16px;
        }
        &:hover::after {
            color: var(--label-hover-color);
        }
    }
    .guilds_pog62O::after { content: 'nav'; }
    .sidebarList_pog62O::after { content: 'channels'; }
    .subtitleContainer_z_gUBg::after { content: 'channel'; }
    .messagesWrapper_8AE1Qq::after { content: 'chat'; }
    .channelTextArea_z_gUBg::after { content: 'input'; }
    .container_86es0b::after { content: 'members'; }
    .panels_pog62O::after { content: 'user'; }
    .topControls_rTsZa_ .subtitleContainer_z_gUBg::after { display: none; }
}
"#;
        let res = compile_stylesheets(&[css], Theme::Darker);
        let shell = res.layout.expect("layout").shell;
        assert_eq!(shell.rail_width, Some(68.));
        assert_eq!(shell.rail_padding_top, Some(12.));
        assert_eq!(shell.rail_padding_bottom, Some(12.));

        let nav = res.panel_labels.guilds.as_ref().expect("nav label");
        assert_eq!(nav.text, "nav");
        assert_eq!(nav.color, Some(0x9999_99ff));
        assert_eq!(nav.hover_color, Some(0xcc88_ffff));
        assert_eq!(nav.background, Some(0x1414_14ff));
        assert_eq!(nav.font_size, 16.);
        assert_eq!(nav.font_weight, Some(500));
        assert_eq!(nav.top, -10.);
        assert_eq!(nav.left, Some(8.));
        assert_eq!(nav.padding_x, 4.);

        assert_eq!(
            res.panel_labels
                .chat_header
                .as_ref()
                .map(|l| l.text.as_str()),
            Some("channel")
        );
        assert_eq!(
            res.panel_labels.composer.as_ref().map(|l| l.text.as_str()),
            Some("input")
        );
        assert_eq!(
            res.panel_labels.members.as_ref().map(|l| l.text.as_str()),
            Some("members")
        );
        assert_eq!(
            res.panel_labels.panels.as_ref().map(|l| l.text.as_str()),
            Some("user")
        );
    }
}
