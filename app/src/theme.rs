//! Neon Nocturno look for the chat window (piece 10 step 5).
//!
//! The lab theme `local-llm-lab/themes/neon-nocturno/skin.css` defines its
//! palette as CSS variables. This module carries the same values into the
//! GPUI component theme: [`apply_neon_nocturno`] repaints the token set that
//! every kit component reads (buttons, textarea, scrollbars, title bar,
//! selection, caret), and the `nn_*` functions hand the exact skin colours
//! to the parts of the window the app paints itself (wallpaper, sidebar,
//! bubbles, approval card).
//!
//! Where skin.css has no direct GPUI equivalent the compromise is written
//! in a comment at the use site (see also the piece 10 step 5 entry in
//! RESULTS.md).

use std::path::PathBuf;

use gpui::*;
use gpui_kit::component::Theme;

/// Hex + alpha helper: `nn_hex(0xFF2E88, 0x33)` is `#FF2E8833`.
fn nn_hex(hex: u32, alpha: u8) -> Hsla {
    Hsla::from(rgb(hex)).alpha(f32::from(alpha) / 255.)
}

// ---------------------------------------------------------------------------
// The skin palette (skin.css `--nn-*` variables)
// ---------------------------------------------------------------------------

/// `--nn-bg` `#050E14`: the base colour under everything, and the fallback
/// while the wallpaper loads or is missing.
pub fn nn_bg() -> Hsla {
    Hsla::from(rgb(0x050E14))
}

/// `--nn-ink` `#E3F4F4`: body text.
pub fn nn_ink() -> Hsla {
    Hsla::from(rgb(0xE3F4F4))
}

/// Dimmed ink for secondary text. skin.css has no dedicated dim variable
/// (the lab dims `--nn-ink` with opacity); this is a fixed blend kept close
/// to that. `#B4CACD` (Juan 2026-12-19): the darker `#8CA7AD` read too dim
/// over the sidebar photo, so the blend leans toward `--nn-ink`.
pub fn nn_dim_ink() -> Hsla {
    Hsla::from(rgb(0xB4CACD))
}

/// `--nn-card` `#081820E0`: the composer and user-bubble card, over the
/// wallpaper.
pub fn nn_card() -> Hsla {
    nn_hex(0x081820, 0xE0)
}

/// `--nn-card-solid` `#0A1C24`: opaque card fill (the approval card cannot
/// show the wallpaper through it without a live blur).
pub fn nn_card_solid() -> Hsla {
    Hsla::from(rgb(0x0A1C24))
}

/// `--nn-line` `#17474D`: hairlines — borders, the scrollbar thumb, the
/// composer edge.
pub fn nn_line() -> Hsla {
    Hsla::from(rgb(0x17474D))
}

/// `--nn-cyan` `#22E4F2`: accent — the sidebar edge, row hovers, focus ring,
/// running dots.
pub fn nn_cyan() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// `--nn-magenta` `#FF2E88`: the user-bubble edge, the selection colour, the
/// new-session button.
pub fn nn_magenta() -> Hsla {
    Hsla::from(rgb(0xFF2E88))
}

/// `--nn-amber` `#FFB347`: the approval card border (the skin has no
/// approval surface; amber is the third neon of the theme).
pub fn nn_amber() -> Hsla {
    Hsla::from(rgb(0xFFB347))
}

/// The veil over the body wallpaper: `rgba(3,9,13,.40)` (skin.css body
/// layer stack).
pub fn nn_veil() -> Hsla {
    nn_hex(0x03090D, 0x66)
}

/// The wash behind the chat column (Juan 2026-12-19): `#03090D` at alpha
/// `0x78`. Over the bright parts of the wallpaper the chat text measured
/// 2.0:1 (muted) and 3.0:1 (body) against the 4.5:1 target. Since piece 10
/// step 6b the layer draws in both states, so the photo stays equally calm
/// and does not jump at the first message.
pub fn nn_chat_wash() -> Hsla {
    nn_hex(0x03090D, 0x78)
}

/// The wash over the sidebar's pre-blurred photo: `#040E14C7`.
pub fn nn_sidebar_overlay() -> Hsla {
    nn_hex(0x040E14, 0xC7)
}

/// The title bar fill: `#040E14B3`, smoked glass over the wallpaper (the
/// kit default is a 55/45 mix gradient, replaced here).
pub fn nn_title_bar() -> Hsla {
    nn_hex(0x040E14, 0xB3)
}

/// New-session button: fill `#FF2E8812`, border `#FF2E8899`, text `#FFD6E8`,
/// glow `0 0 10px #FF2E8833` (skin.css).
pub fn nn_new_session_bg() -> Hsla {
    nn_hex(0xFF2E88, 0x12)
}

pub fn nn_new_session_border() -> Hsla {
    nn_hex(0xFF2E88, 0x99)
}

pub fn nn_new_session_text() -> Hsla {
    Hsla::from(rgb(0xFFD6E8))
}

pub fn nn_new_session_glow() -> Hsla {
    nn_hex(0xFF2E88, 0x33)
}

/// Session rows: hover `#22E4F214`, active `#22E4F224` (skin.css).
pub fn nn_row_hover() -> Hsla {
    nn_hex(0x22E4F2, 0x14)
}

pub fn nn_row_active() -> Hsla {
    nn_hex(0x22E4F2, 0x24)
}

/// User-bubble glow: `-4px 0 14px #FF2E8822` (skin.css).
pub fn nn_bubble_glow() -> Hsla {
    nn_hex(0xFF2E88, 0x22)
}

/// Text selection: `#FF2E8866` (skin.css).
pub fn nn_selection() -> Hsla {
    nn_hex(0xFF2E88, 0x66)
}

/// Primary buttons (Send, Allow once): the skin's magenta tube, darkened
/// for rest and lit for hover. skin.css styles the lab's own send button;
/// these two hexes are the app's equivalent pair.
pub fn nn_button_primary() -> Hsla {
    Hsla::from(rgb(0xC21E6A))
}

pub fn nn_button_primary_hover() -> Hsla {
    Hsla::from(rgb(0xE02A7C))
}

/// Secondary buttons (Deny): a soft cyan chip, the skin's ghost-button
/// language (`#22E4F222` fill family) without the border width the kit
/// does not draw for this variant.
pub fn nn_button_secondary() -> Hsla {
    nn_hex(0x22E4F2, 0x22)
}

pub fn nn_button_secondary_hover() -> Hsla {
    nn_hex(0x22E4F2, 0x33)
}

/// Where the wallpapers live: `$HOME/.local/share/dsh-rs/theme`. The app
/// copies the lab theme's `wallpaper.jpg` and `wallpaper-blur.jpg` there
/// (see RESULTS.md); the layout tests point `theme_dir` somewhere empty to
/// exercise the image fallbacks.
pub fn default_theme_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/share/dsh-rs/theme"))
        .unwrap_or_else(|| PathBuf::from(".local/share/dsh-rs/theme"))
}

/// Repaint the component theme with the Neon Nocturno palette. Call once at
/// startup, after `Theme::change(ThemeMode::Dark, ...)`. The kit projects
/// these colours onto the scrollbar theme on every theme update, so the
/// scrollbar tokens below reach the real scrollbars through `sync_base`.
pub fn apply_neon_nocturno(cx: &mut App) {
    Theme::update(cx, |theme| {
        // Surfaces.
        theme.colors.background = nn_bg();
        theme.colors.foreground = nn_ink();
        theme.colors.muted = nn_card_solid();
        theme.colors.muted_foreground = nn_dim_ink();
        theme.colors.border = nn_line();
        theme.colors.input = nn_line();
        // Accent: the neon cyan of the sidebar edge, row hovers and dots.
        theme.colors.accent = nn_cyan();
        theme.colors.accent_foreground = nn_bg();
        // Focus ring and caret. skin.css focuses the composer with a cyan
        // border and a cyan caret glow; GPUI paints the caret in one colour,
        // the magenta of the skin's selection.
        theme.colors.ring = nn_cyan();
        theme.colors.caret = nn_magenta();
        theme.colors.selection = nn_selection();
        // Buttons: Send and Allow once are magenta tubes; Deny is the soft
        // cyan chip. Danger (Stop) keeps the kit's red.
        theme.colors.primary = nn_button_primary();
        theme.colors.primary_hover = nn_button_primary_hover();
        theme.colors.primary_active = nn_button_primary_hover();
        theme.colors.primary_foreground = nn_new_session_text();
        theme.colors.button_primary = nn_button_primary();
        theme.colors.button_primary_hover = nn_button_primary_hover();
        theme.colors.button_primary_active = nn_button_primary_hover();
        theme.colors.button_primary_foreground = nn_new_session_text();
        theme.colors.secondary = nn_button_secondary();
        theme.colors.secondary_hover = nn_button_secondary_hover();
        theme.colors.secondary_active = nn_button_secondary_hover();
        theme.colors.secondary_foreground = nn_cyan();
        theme.colors.button_secondary = nn_button_secondary();
        theme.colors.button_secondary_hover = nn_button_secondary_hover();
        theme.colors.button_secondary_active = nn_button_secondary_hover();
        theme.colors.button_secondary_foreground = nn_cyan();
        // Title bar: smoked glass over the wallpaper.
        theme.colors.title_bar = nn_title_bar();
        theme.colors.title_bar_border = nn_line();
        // Scrollbars: transparent track, teal thumb, cyan on hover. The kit
        // draws the thumb 6 px wide (8 px on hover) in a 16 px slot; the
        // skin's 8 px track is not reachable from the component theme.
        theme.colors.scrollbar = Hsla::transparent_black();
        theme.colors.scrollbar_thumb = nn_line();
        theme.colors.scrollbar_thumb_hover = nn_cyan();
        // Controls round to the skin's 8 px.
        theme.radius = px(8.);
    });
}
