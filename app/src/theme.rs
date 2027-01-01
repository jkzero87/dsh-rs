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

use std::borrow::Cow;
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

/// The title bar's one dim ink (title bar clean-up, Juan 2026-12-31):
/// `#8FB9BF` — the git text in every state, the time detail and the step
/// text. [`nn_dim_ink`] stays for the rest of the window.
pub fn nn_bar_dim_ink() -> Hsla {
    Hsla::from(rgb(0x8FB9BF))
}

/// The flat fill of the title bar (one background, Juan 2026-12-31):
/// `#060A12` at alpha `0xF9` — about what the two old layers gave
/// together, `nn_title_bar` under the old cell fill. The bar and every
/// cell wear it, one colour, so the corner without a cell — the window
/// buttons — no longer looks lighter.
pub fn nn_title_cell() -> Hsla {
    nn_hex(0x060A12, 0xF9)
}

/// `--nn-card`: the composer and user-bubble card, over the wallpaper.
/// Neon over darkness (Juan 2026-12-24): `#03090D` at alpha `0xEB` — the
/// card sinks into the darkness and only its edges carry colour.
pub fn nn_card() -> Hsla {
    nn_hex(0x03090D, 0xEB)
}

/// `--nn-card-solid`: opaque card fill (the approval card cannot
/// show the wallpaper through it without a live blur). Neon over darkness
/// (Juan 2026-12-24): `#050E14`.
pub fn nn_card_solid() -> Hsla {
    Hsla::from(rgb(0x050E14))
}

/// Markdown table header row: [`nn_card_solid`] one step lighter toward
/// [`nn_line`], so the header reads as a raised band over the table body.
/// Juan 2026-12-22: tables rendered on the near-black theme surface; the body
/// now sits on the card colour and the header is slightly lighter. The lift is
/// guarded by `table_head_reads_as_one_step_above_the_body` at the bottom.
pub fn nn_table_head() -> Hsla {
    // Neon over darkness (Juan 2026-12-24): #0A1D24, nn_card_solid #050E14
    // lifted toward nn_line #124048 (5,14,20 -> 10,29,36).
    Hsla::from(rgb(0x0A1D24))
}

/// `--nn-line`: hairlines — borders, the scrollbar thumb, the composer
/// edge. Neon over darkness (Juan 2026-12-24): `#124048`.
pub fn nn_line() -> Hsla {
    Hsla::from(rgb(0x124048))
}

/// `--nn-cyan` `#22E4F2`: accent — the sidebar edge, row hovers, focus ring,
/// running dots.
pub fn nn_cyan() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// The tooltip's border (dock-polish task STEP 3): `--nn-cyan` at a depth
/// that reads as a cyan-tinted hairline over the solid card — the tooltip
/// opens beside the sidebar, and the tint ties it to the row's hover edge.
pub fn nn_tooltip_border() -> Hsla {
    nn_cyan().alpha(0.35)
}

/// The `accent` token: `--nn-cyan` at alpha 0.14. gpui-base paints inline
/// code's background from `colors.accent`, and full `nn_cyan` behind `code`
/// read as a solid neon bar (Juan 2026-12-21). The parts that must stay
/// bright — the running dot, the focus ring — call [`nn_cyan`] directly.
pub fn nn_accent() -> Hsla {
    nn_cyan().alpha(0.14)
}

/// Text over accent-tinted surfaces: a light cyan leaning to white.
/// `#8BE9F5` measures 13.96:1 against `nn_bg` (WCAG 2.1), well over the
/// 4.5:1 floor the test at the bottom of this file guards.
pub fn nn_accent_foreground() -> Hsla {
    Hsla::from(rgb(0x8BE9F5))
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

/// The model control's state "up with the right model" (Rustia, Juan
/// 2026-12-24): `#39E58C`. The colour of the control's dot only
/// (composer.rs); the text and caret keep their own colours.
pub fn nn_model_up() -> Hsla {
    Hsla::from(rgb(0x39E58C))
}

/// The veil over the body wallpaper: `rgba(3,9,13,.40)` (skin.css body
/// layer stack).
pub fn nn_veil() -> Hsla {
    nn_hex(0x03090D, 0x66)
}

/// The veil for a wallpaper setting (settings task part 1): the same
/// `#03090D` base, a different alpha per choice — soft `0x40`, medium
/// `0x66` (today's veil), dark `0x99`. An unknown value is medium.
pub fn nn_veil_for(wallpaper: &str) -> Hsla {
    match wallpaper {
        "soft" => nn_hex(0x03090D, 0x40),
        "dark" => nn_hex(0x03090D, 0x99),
        _ => nn_veil(),
    }
}

/// The wash behind the chat column (Juan 2026-12-19): `#03090D` at alpha
/// `0x78`. Over the bright parts of the wallpaper the chat text measured
/// 2.0:1 (muted) and 3.0:1 (body) against the 4.5:1 target. Since piece 10
/// step 6b the layer draws in both states, so the photo stays equally calm
/// and does not jump at the first message.
pub fn nn_chat_wash() -> Hsla {
    nn_hex(0x03090D, 0x78)
}

/// The area of the chat outside the reading column (2026-12-30):
/// `#0A1C24` at alpha `0xE6`. Lighter than the reading panel, so the
/// column of text stands out from the area around it.
pub fn nn_chat_outside() -> Hsla {
    nn_hex(0x0A1C24, 0xE6)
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

/// The title bar's three coloured sections (Rustia redesign 1, Juan
/// 2026-12-24): the brand cell, the project and task cells and the GPU
/// cell. Neon over darkness (Juan 2026-12-24): `#03151A`, `#0A0818` and
/// `#16050E`, each at 92% alpha — almost black, the neon lives in the
/// lines between them. Title bar clean-up (Juan 2026-12-31): the brand,
/// project and task cells wear [`nn_title_cell`] instead; only the
/// per-card GPU cell still uses [`nn_title_right`].
#[allow(dead_code)]
pub fn nn_title_left() -> Hsla {
    nn_hex(0x03151A, 0xEB)
}

#[allow(dead_code)]
pub fn nn_title_middle() -> Hsla {
    nn_hex(0x0A0818, 0xEB)
}

pub fn nn_title_right() -> Hsla {
    nn_hex(0x16050E, 0xEB)
}

/// The title bar's status badges (Juan 2026-12-23): "n WORKING" is a
/// `#0E3A42` fill with `#3FA3AD` text; "n NEEDS YOU" is a `#3A1A2B` fill
/// with a 1 px `#8A3D62` border and `#F0B8CE` text.
pub fn nn_badge_working_bg() -> Hsla {
    Hsla::from(rgb(0x0E3A42))
}

pub fn nn_badge_working_text() -> Hsla {
    Hsla::from(rgb(0x3FA3AD))
}

pub fn nn_badge_needs_you_bg() -> Hsla {
    Hsla::from(rgb(0x3A1A2B))
}

pub fn nn_badge_needs_you_border() -> Hsla {
    Hsla::from(rgb(0x8A3D62))
}

pub fn nn_badge_needs_you_text() -> Hsla {
    Hsla::from(rgb(0xF0B8CE))
}

/// A graphics card at or above 80 degrees paints its temperature `#D9A441`.
pub fn nn_gpu_hot() -> Hsla {
    Hsla::from(rgb(0xD9A441))
}

/// The temperature of a card paints its colour (Juan 2026-12-30): a straight
/// line per RGB channel between the stops 35 -> `#4DA3FF`, 50 -> `#5FD3C4`,
/// 62 -> `#FFD24D`, 72 -> `#FF8A3D`, 82 -> `#FF3B30`. Below 35 the first
/// colour, above 82 the last one.
pub fn temp_color(temp_c: u32) -> Hsla {
    const STOPS: [(u32, u32); 5] = [
        (35, 0x4DA3FF),
        (50, 0x5FD3C4),
        (62, 0xFFD24D),
        (72, 0xFF8A3D),
        (82, 0xFF3B30),
    ];
    if temp_c <= STOPS[0].0 {
        return Hsla::from(rgb(STOPS[0].1));
    }
    if temp_c >= STOPS[4].0 {
        return Hsla::from(rgb(STOPS[4].1));
    }
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if temp_c <= t1 {
            let span = f64::from(t1 - t0);
            let mix = |shift: u32| {
                let a = f64::from((c0 >> shift) & 0xFF);
                let b = f64::from((c1 >> shift) & 0xFF);
                let f = f64::from(temp_c - t0) / span;
                (a + (b - a) * f).round() as u32
            };
            let mixed = (mix(16) << 16) | (mix(8) << 8) | mix(0);
            return Hsla::from(rgb(mixed));
        }
    }
    unreachable!()
}

/// New-session button, the bigger one (Juan 2026-12-24): the fill stays
/// `#0A0308` at alpha `0xEB` (Neon over darkness — it was the magenta
/// tint `#FF2E8812` before that). The border goes full `#FF2E88` (it was
/// `#FF2E8899`) and 1.5 px wide; the glow `#FF2E88` at alpha `0x55` with
/// 16 px blur (it was alpha `0x33` with 10 px); hover fills `#FF2E88` at
/// alpha `0x26` and pressed at `0x40` (both were the resting fill); the
/// text stays `#FFD6E8`.
pub fn nn_new_session_bg() -> Hsla {
    nn_hex(0x0A0308, 0xEB)
}

/// The hover fill: `#FF2E88` at alpha `0x26` (the bigger New session
/// button, Juan 2026-12-24; the resting fill was the hover colour until
/// now).
pub fn nn_new_session_hover() -> Hsla {
    nn_hex(0xFF2E88, 0x26)
}

/// The pressed fill: `#FF2E88` at alpha `0x40` (the bigger New session
/// button, Juan 2026-12-24).
pub fn nn_new_session_active() -> Hsla {
    nn_hex(0xFF2E88, 0x40)
}

pub fn nn_new_session_border() -> Hsla {
    nn_hex(0xFF2E88, 0xFF)
}

pub fn nn_new_session_text() -> Hsla {
    Hsla::from(rgb(0xFFD6E8))
}

pub fn nn_new_session_glow() -> Hsla {
    nn_hex(0xFF2E88, 0x55)
}

/// The plus sign's glow: `#FF2E88` at alpha `0x80`, 6 px blur (the bigger
/// New session button, Juan 2026-12-24).
pub fn nn_new_session_plus_glow() -> Hsla {
    nn_hex(0xFF2E88, 0x80)
}

/// The hover tint (skin.css `--nn-row-hover` `#22E4F214`): the composer's
/// hover keeps it. The sidebar rows left the row hover for the card edge
/// (Rustia redesign 2, Juan 2026-12-24).
pub fn nn_row_hover() -> Hsla {
    nn_hex(0x22E4F2, 0x14)
}

// ---------------------------------------------------------------------------
// Session cards (Rustia redesign 2, Juan 2026-12-24): every sidebar row is a
// card — radius 10, a 1 px edge, 12 px by 10 px of padding — with the lit
// colours for the open session and the running one.
// ---------------------------------------------------------------------------

/// The resting card edge: `#124752` (Neon over darkness, Juan
/// 2026-12-24; the resting hairline was `#1C8F9C`).
pub fn nn_row_card_border() -> Hsla {
    Hsla::from(rgb(0x124752))
}

/// The resting card fill: `#02060A` at alpha `0xEB` (Neon over darkness,
/// Juan 2026-12-24), over the wallpaper. The quick chats and the card
/// waiting for approval wear it too.
pub fn nn_row_card_bg() -> Hsla {
    nn_hex(0x02060A, 0xEB)
}

/// The open session's and the running session's card fill: `#03141B` at
/// alpha `0xF0` (Neon over darkness, Juan 2026-12-24). Their edge is
/// [`nn_cyan`] `#22E4F2`.
pub fn nn_row_open_bg() -> Hsla {
    nn_hex(0x03141B, 0xF0)
}

/// The normal card's glow: `#22E4F2` at alpha `0x1A`, 10 px blur
/// (Neon over darkness, Juan 2026-12-24).
pub fn nn_row_card_glow() -> Hsla {
    nn_hex(0x22E4F2, 0x1A)
}

/// The open session's glow: `#22E4F2` at alpha `0x55`, 14 px blur
/// (Neon over darkness, Juan 2026-12-24).
pub fn nn_row_open_glow() -> Hsla {
    nn_hex(0x22E4F2, 0x55)
}

/// The running card's shadow: `#22E4F2` at alpha `0x80`, 16 px blur
/// (Neon over darkness, Juan 2026-12-24; the open session's glow was
/// the running card's until now).
pub fn nn_row_running_glow() -> Hsla {
    nn_hex(0x22E4F2, 0x80)
}

/// The black shadow every card carries under its glow (Neon over
/// darkness, Juan 2026-12-24): `#000000` at alpha `0xBF`, 12 px blur,
/// 4 px down.
pub fn nn_row_card_shadow() -> Hsla {
    nn_hex(0x000000, 0xBF)
}

/// The resting card's title: `#D8BCC9` (Neon over darkness, Juan
/// 2026-12-24). The open session, the running one and the card waiting
/// for approval keep the lit `#FFD6E8` of [`nn_new_session_text`].
pub fn nn_row_title() -> Hsla {
    Hsla::from(rgb(0xD8BCC9))
}

/// The running card's progress bar track: `#17474D` (the same colour as
/// [`nn_line`], kept its own name at the bar's use).
pub fn nn_progress_track() -> Hsla {
    Hsla::from(rgb(0x17474D))
}

/// The running card's progress bar fill: `#FFB347` (the same amber as
/// [`nn_amber`], kept its own name at the bar's use).
pub fn nn_progress_fill() -> Hsla {
    Hsla::from(rgb(0xFFB347))
}

/// User-bubble glow: `-4px 0 14px #FF2E8822` (skin.css).
pub fn nn_bubble_glow() -> Hsla {
    nn_hex(0xFF2E88, 0x22)
}

/// Text selection: `#FF2E8866` (skin.css).
pub fn nn_selection() -> Hsla {
    nn_hex(0xFF2E88, 0x66)
}

// ---------------------------------------------------------------------------
// Piece 11: the file-changes card's diff colours
// ---------------------------------------------------------------------------
//
// The skin has no diff palette, so the card brings its own: added lines in a
// green, removed lines in a red, each on a dark tint of its own hue so the
// two read apart at a glance. Every text colour is measured against the
// surface it sits on by the contrast tests at the bottom of this file (WCAG
// 2.1, the 4.5:1 floor the accent foreground already guards).

/// Added-line text: `#7EE787`, a soft neon green. Reads on the added tint
/// and on the card (the tests guard both).
pub fn nn_diff_add_fg() -> Hsla {
    Hsla::from(rgb(0x7EE787))
}

/// The tint behind an added line: `#0D2818`, the green at a depth that keeps
/// the card's neon look and leaves the text far above the contrast floor.
pub fn nn_diff_add_bg() -> Hsla {
    Hsla::from(rgb(0x0D2818))
}

/// Removed-line text: `#FF7B72`, a soft neon red.
pub fn nn_diff_del_fg() -> Hsla {
    Hsla::from(rgb(0xFF7B72))
}

/// The tint behind a removed line: `#2E1518`, the red darkened to a surface.
pub fn nn_diff_del_bg() -> Hsla {
    Hsla::from(rgb(0x2E1518))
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

// ---------------------------------------------------------------------------
// Fonts (design task step 1)
// ---------------------------------------------------------------------------

/// The body/prose family. The three weights (500/600/700) are distinct faces
/// of this one family, so `font_family` + `font_weight` pick the face. Only
/// 500/600/700 are embedded — never request 400.
pub const DOSSIS_FAMILY: &str = "Dosis";

/// The monospace family: code, diffs and every status marker (✓ ✗ ▸ ▾ ▶ ⋯ ○),
/// which Dosis has no glyphs for. One constant replaces every
/// `font_family("monospace")` in the window.
pub const MONO: &str = "JetBrains Mono";

// Text sizes (design task step 2), named in one place. `TEXT_BODY` is the
// body size and the theme's rem base; `TEXT_SMALL` is secondary text;
// `TEXT_LABEL` is the 12 px HUD label (see [`hud_label`]).
pub const TEXT_BODY: Pixels = px(17.);
pub const TEXT_SMALL: Pixels = px(15.);
pub const TEXT_LABEL: Pixels = px(12.);

/// Body text size, the rem base (design task step 1).
pub const BODY_FONT_SIZE: Pixels = TEXT_BODY;

/// The title bar's height (Rustia redesign 1, Juan 2026-12-24): the bar,
/// its cells and the neon line at its bottom edge.
pub const TITLE_H: Pixels = px(62.);

// The embedded static faces. Dosis ships upstream as a variable font; these
// are its wght=500/600/700 instances (fonttools varLib.instancer, see
// RESULTS.md). JetBrains Mono Regular is the only weight embedded. The TTFs
// and their OFL licences live in `app/assets/fonts`.
static DOSIS_MEDIUM: &[u8] = include_bytes!("../assets/fonts/Dosis-Medium.ttf");
static DOSIS_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/Dosis-SemiBold.ttf");
static DOSIS_BOLD: &[u8] = include_bytes!("../assets/fonts/Dosis-Bold.ttf");
static JETBRAINS_MONO_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

/// The embedded font files as byte blobs, in registration order.
pub fn embedded_fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(DOSIS_MEDIUM),
        Cow::Borrowed(DOSIS_SEMIBOLD),
        Cow::Borrowed(DOSIS_BOLD),
        Cow::Borrowed(JETBRAINS_MONO_REGULAR),
    ]
}

/// Register the embedded fonts with the text system. Returns `Err` with the
/// backend's reason when the faces cannot be loaded; the caller then keeps
/// today's fonts (design task step 1: the window must still open).
pub fn register_embedded_fonts(text_system: &TextSystem) -> Result<()> {
    text_system.add_fonts(embedded_fonts())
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
///
/// `fonts_registered` is whether [`register_embedded_fonts`] succeeded. When
/// it did, the theme switches to the embedded Dosis / JetBrains Mono faces
/// (design task step 1); when it did not, today's fonts stay and the window
/// still opens.
pub fn apply_neon_nocturno(cx: &mut App, fonts_registered: bool) {
    Theme::update(cx, |theme| {
        // Surfaces.
        theme.colors.background = nn_bg();
        theme.colors.foreground = nn_ink();
        theme.colors.muted = nn_card_solid();
        theme.colors.muted_foreground = nn_dim_ink();
        theme.colors.border = nn_line();
        theme.colors.input = nn_line();
        // Tooltips nobody can read (window task): the window's normal light
        // ink over the solid card. The kit's own tooltip draws
        // `popover_foreground` over the `popover` surface, so the two tokens
        // carry every plain-text tooltip the kit draws (the composer's
        // controls); the app's own tooltip cards (StripTooltip, PathTooltip,
        // the row tooltip) paint the same pair themselves.
        theme.colors.popover = nn_card_solid();
        theme.colors.popover_foreground = nn_ink();
        // Accent: --nn-cyan at alpha 0.14, the faint tint gpui-base paints
        // behind inline `code` (full nn_cyan read as a neon bar). The bright
        // uses — the running dot, the focus ring — call nn_cyan() directly.
        theme.colors.accent = nn_accent();
        theme.colors.accent_foreground = nn_accent_foreground();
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
        // The ghost ink (code blocks task): the ghost variant — the code
        // block's copy button among them — takes its resting text from this
        // token and its hover text from `accent_foreground`, brighter than
        // the dim ink. The kit's own default is a dim neutral; the window's
        // dim ink keeps every ghost button on the window's secondary ink.
        theme.colors.secondary_foreground = nn_dim_ink();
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
        // Fonts (design task step 1): the embedded Dosis body at 17 px and
        // JetBrains Mono for code and markers. Only when the faces actually
        // registered — otherwise today's fonts stay (the window still opens).
        if fonts_registered {
            theme.font_family = DOSSIS_FAMILY.into();
            theme.font_size = BODY_FONT_SIZE;
            theme.mono_font_family = MONO.into();
            theme.mono_font_size = px(13.);
        }
    });
}

// ---------------------------------------------------------------------------
// Design tokens and HUD parts (design task step 2)
// ---------------------------------------------------------------------------
//
// The spacing and width tokens the window agrees on, plus three small
// reusable HUD pieces drawn with plain divs. The text-size tokens
// (TEXT_BODY / TEXT_SMALL / TEXT_LABEL) live with the fonts above.

/// Spacing scale: the gaps, paddings and margins of the HUD, named once.
/// SP_SM and SP_MD complete the 4/8/12/16/24 scale; the window's 8 px and
/// 12 px spacing is set through the kit's gap and padding helpers, so these
/// two have no loose `px()` call to replace and stay unused here on purpose.
pub const SP_XS: Pixels = px(4.);
#[allow(dead_code)]
pub const SP_SM: Pixels = px(8.);
#[allow(dead_code)]
pub const SP_MD: Pixels = px(12.);
pub const SP_LG: Pixels = px(16.);
pub const SP_XL: Pixels = px(24.);

/// The reading column (sidebar task step 3): messages, rows, cards, the task
/// list and the composer share one centred column whose text width Juan
/// drags with a handle on each panel edge. The limits and the default, in
/// px; `resolve_reading_width` in main.rs turns them and the saved
/// preference into the width to draw.
pub const READING_WIDTH_MIN: f32 = 640.;
pub const READING_WIDTH_DEFAULT: f32 = 760.;
/// The room the reading column keeps for its two drag handles and the safe
/// edge: the text width never exceeds `chat width - READING_EDGE_BUDGET`
/// (dsh's `CONTENT_EDGE_BUDGET`).
pub const READING_EDGE_BUDGET: f32 = 176.;
/// The reading panel behind the transcript is the text width plus this
/// gutter (24 px each side, [`SP_XL`]).
pub const READING_PANEL_GUTTER: f32 = 48.;

/// The session sidebar's width limits and default, in px (sidebar task step
/// 3): Juan drags its right edge; `resolve_sidebar_width` in main.rs clamps
/// the saved preference so the chat area keeps at least [`CHAT_MIN_WIDTH`]
/// when the window allows it.
pub const SIDEBAR_WIDTH_MIN: f32 = 240.;
pub const SIDEBAR_WIDTH_DEFAULT: f32 = 300.;
pub const SIDEBAR_WIDTH_MAX: f32 = 480.;
/// The chat area never goes below 640 px of text plus the 48 px panel
/// gutter — the least a reading column may keep.
pub const CHAT_MIN_WIDTH: f32 = 688.;

/// The HUD label colour: a muted cyan that reads as a system label rather
/// than body text. The contrast test below holds it to the 4.5:1 floor.
pub fn nn_hud_label() -> Hsla {
    Hsla::from(rgb(0x6FB9C2))
}

/// The "off" fill of the segment bars: a dark teal block.
pub fn nn_segment_empty() -> Hsla {
    Hsla::from(rgb(0x12343B))
}

/// A fixed HUD label: monospace, 12 px, the muted HUD cyan. For fixed labels
/// only — the ones written in upper case like "TODAY //" or "CTX" — never for
/// file or folder names, which are content, not labels.
pub fn hud_label(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .font_family(MONO)
        .text_size(TEXT_LABEL)
        .text_color(nn_hud_label())
        .child(text.into())
}

/// Two cyan L-shaped HUD corners — 10 px arms, 2 px thick — for the
/// top-left and bottom-right of a card. Add as the card's last child; the
/// card must be `relative`, have square corners and a 1 px [`nn_line`]
/// border, and the corners sit over that border.
pub fn hud_corners() -> impl IntoElement {
    hud_corners_color(nn_cyan())
}

/// [`hud_corners`] in another neon. The approval card draws its corners in
/// amber (design task step 5); the rest of the HUD keeps cyan.
pub fn hud_corners_color(color: Hsla) -> impl IntoElement {
    let top_left = div()
        .absolute()
        .top_0()
        .left_0()
        .w(px(10.))
        .h(px(10.))
        .child(div().absolute().top_0().left_0().w(px(10.)).h(px(2.)).bg(color))
        .child(div().absolute().top_0().left_0().w(px(2.)).h(px(10.)).bg(color));
    let bottom_right = div()
        .absolute()
        .bottom_0()
        .right_0()
        .w(px(10.))
        .h(px(10.))
        .child(div().absolute().bottom_0().right_0().w(px(10.)).h(px(2.)).bg(color))
        .child(div().absolute().bottom_0().right_0().w(px(2.)).h(px(10.)).bg(color));
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .child(top_left)
        .child(bottom_right)
}

/// The task line's bar with the current segment half lit (STEP 1 of the
/// status strip task): the first `filled` blocks full cyan, the `half`-th
/// block — the current item's — at half brightness, the rest the dark teal
/// "off" fill. `half` is `None` when nothing is half lit: a stale list (the
/// turn ended) or all items done.
pub fn segment_bar_step(filled: usize, half: Option<usize>, total: usize) -> impl IntoElement {
    let filled = filled.min(total);
    div()
        .flex()
        .flex_row()
        .children((0..total).map(|i| {
            let color = if i < filled {
                nn_cyan()
            } else if Some(i) == half {
                nn_cyan().alpha(0.5)
            } else {
                nn_segment_empty()
            };
            let mut block = div().w(px(7.)).h(px(9.)).bg(color);
            if i > 0 {
                block = block.ml(px(2.));
            }
            block
        }))
}

// ---------------------------------------------------------------------------
// The bottom dock (window dock task STEP 3, dock-polish task STEP 1)
//
// Every colour the dock draws lives here, named. Where a value repeats a
// skin colour the comment says so — the dock keeps its own name so the two
// can drift apart without touching the other's use sites.
// ---------------------------------------------------------------------------

// Dock-polish task STEP 1: the dock cell's sizes, named in one place. The
// cells fill the dock edge to edge and down to the window's bottom edge;
// each keeps 18 px of padding inside. Label 13 px, main value 24 px, detail
// line 15 px; the bar row is one fixed height (16 px) so the four cells'
// rows sit at the same height.
/// A dock cell's HUD label: 13 px.
pub const DOCK_LABEL_SIZE: Pixels = px(13.);
/// A dock cell's main value: 24 px.
pub const DOCK_VALUE_SIZE: Pixels = px(24.);
/// A dock cell's detail line: 15 px.
pub const DOCK_DETAIL_SIZE: Pixels = px(15.);
/// The bar row's fixed height: 16 px, the thin bars centred in it.
pub const DOCK_BAR_ROW_H: Pixels = px(16.);
/// The padding inside a dock cell: 18 px.
pub const DOCK_CELL_PADDING: Pixels = px(18.);
/// The dock controls row's controls — folder, High, model, Send/Stop — all
/// at one height, vertically centred, with 10 px of space above and below.
pub const DOCK_CONTROL_H: Pixels = px(28.);
/// The dock controls row's space above and below the controls: 10 px.
pub const DOCK_CONTROL_GAP: Pixels = px(10.);

// Dock cells task STEP 2: the cell is three rows instead of four, each at a
// fixed height, so the four cells keep the same height whatever they show.
// Row 1 holds the HUD label and the main value on one baseline (the label at
// the left edge, the value ending at the right padding), row 2 the bar, row
// 3 the detail in two parts — one at the left edge, one at the right.
/// The label + value row's fixed height: 34 px.
pub const DOCK_CELL_ROW1_H: Pixels = px(34.);
/// The two-part detail row's fixed height: 19 px.
pub const DOCK_CELL_ROW3_H: Pixels = px(19.);
/// The line height the label and the value draw at inside row 1: 30 px. The
/// label is pushed down by the difference of the two fonts' baseline offsets
/// at this line height, so their baselines meet.
pub const DOCK_CELL_ROW1_L: Pixels = px(30.);
/// The dock controls' inner horizontal padding: 10 px each side — the folder
/// chip, the effort control and Send/Stop all keep it (dock cells task
/// STEP 2).
pub const DOCK_CHIP_PAD_X: Pixels = px(10.);

/// The dock's top edge: a 2 px line, left to right. The first stop repeats
/// [`nn_cyan`] `#22E4F2`, the second [`nn_magenta`] `#FF2E88`; named here so
/// the edge keeps one gradient.
pub fn dock_edge_from() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// The edge's right stop — `#FF2E88`, the same value as [`nn_magenta`].
pub fn dock_edge_to() -> Hsla {
    Hsla::from(rgb(0xFF2E88))
}

/// The soft cyan glow under the edge: `#22E4F2` at alpha `0x40` (Neon over
/// darkness, Juan 2026-12-24; it was `0x59`), blurred 8 px at the use.
pub fn dock_edge_glow() -> Hsla {
    nn_hex(0x22E4F2, 0x40)
}

/// The dock background's top stop: `#050E14` (Neon over darkness, Juan
/// 2026-12-24; it was `#0E2431`). The gradient runs down to
/// [`dock_bg_bottom`], opaque.
pub fn dock_bg_top() -> Hsla {
    Hsla::from(rgb(0x050E14))
}

/// The dock background's bottom stop: `#020609` (Neon over darkness, Juan
/// 2026-12-24; it was `#07131C`). The cells' gradients also end here.
pub fn dock_bg_bottom() -> Hsla {
    Hsla::from(rgb(0x020609))
}

/// The step counter's tag: a small solid cyan fill — `#22E4F2`, the same
/// value as [`nn_cyan`] — with near-black `#04141B` text.
pub fn dock_tag_bg() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// The step counter's tag text: `#04141B`.
pub fn dock_tag_text() -> Hsla {
    Hsla::from(rgb(0x04141B))
}

/// The step segments, 22 x 6 px: done cyan (`#22E4F2`, [`nn_cyan`]),
/// current magenta (`#FF2E88`, [`nn_magenta`]), pending the dark teal
/// `#17404A`.
pub fn dock_seg_done() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// The current step's segment: magenta `#FF2E88`.
pub fn dock_seg_current() -> Hsla {
    Hsla::from(rgb(0xFF2E88))
}

/// A pending step's segment: `#17404A`.
pub fn dock_seg_pending() -> Hsla {
    Hsla::from(rgb(0x17404A))
}



/// The text box: sunken, `#02060A` (Neon over darkness, Juan 2026-12-24;
/// it was `#040C13`), with a 1 px `#124752` border (it was `#1D5561`) and
/// radius 8; [`dock_textbox_focus`] — `#22E4F2`, [`nn_cyan`] — while the
/// textarea has focus.
pub fn dock_textbox_bg() -> Hsla {
    Hsla::from(rgb(0x02060A))
}

/// The text box's resting border: `#124752` (Neon over darkness, Juan
/// 2026-12-24; it was `#1D5561`).
pub fn dock_textbox_border() -> Hsla {
    Hsla::from(rgb(0x124752))
}

/// The text box's focused border: `#22E4F2`, the same value as
/// [`nn_cyan`].
pub fn dock_textbox_focus() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// The composer card's focused border (Neon over darkness, Juan
/// 2026-12-24): `#22E4F2` at alpha `0xB3` — the session composer's card
/// lights up while its text box has the focus. New dock step 1/3: the card
/// is gone; the colour draws the 1 px focus line under the text row.
pub fn dock_card_focus_border() -> Hsla {
    nn_hex(0x22E4F2, 0xB3)
}

/// The dock controls' plain text — the folder: `#39E58C` (Rustia, Juan
/// 2026-12-24; it was `#7FD6DE`). The folder control is the only user —
/// its text and caret (composer.rs).
pub fn dock_control_folder_text() -> Hsla {
    Hsla::from(rgb(0x39E58C))
}

/// The dock controls' plain text — effort and permission: `#F0A8C8`.
pub fn dock_control_pink_text() -> Hsla {
    Hsla::from(rgb(0xF0A8C8))
}

/// The permission control's plain text — "Ask": `#8FD9A8`.
pub fn dock_control_ask_text() -> Hsla {
    Hsla::from(rgb(0x8FD9A8))
}

/// The permission control's plain text — "Auto": `#E8C07A`.
pub fn dock_control_auto_text() -> Hsla {
    Hsla::from(rgb(0xE8C07A))
}

/// The dock controls' plain text — the model name: `#A99BE8`.
pub fn dock_control_model_text() -> Hsla {
    Hsla::from(rgb(0xA99BE8))
}

/// The dock controls' hover background: `#12303A`, radius 6.
pub fn dock_control_hover_bg() -> Hsla {
    Hsla::from(rgb(0x12303A))
}

/// Stop (Neon over darkness, Juan 2026-12-24): fill `#16050E`, 1 px
/// `#FF2E88` border, `#FF2E88` square. The fill was solid `#FF2E88` with
/// `#2B0014` text.
pub fn dock_stop_bg() -> Hsla {
    Hsla::from(rgb(0x16050E))
}

/// Stop's hover fill (Neon over darkness, Juan 2026-12-24): its border
/// colour `#FF2E88` at alpha `0x33`.
pub fn dock_stop_hover_bg() -> Hsla {
    nn_hex(0xFF2E88, 0x33)
}

/// Send's fill (Neon over darkness, Juan 2026-12-24): `#03141B`, with a
/// 1 px `#22E4F2` border and a `#22E4F2` arrow. The fill was solid cyan
/// with `#04141B` text.
pub fn dock_send_bg() -> Hsla {
    Hsla::from(rgb(0x03141B))
}

/// Send's hover fill (Neon over darkness, Juan 2026-12-24): its border
/// colour `#22E4F2` at alpha `0x33`.
pub fn dock_send_hover_bg() -> Hsla {
    nn_hex(0x22E4F2, 0x33)
}

/// The cells' 1 px separators: `#123039`.
pub fn dock_cell_sep() -> Hsla {
    Hsla::from(rgb(0x123039))
}

/// The cells' detail line: 15 px `#A8C6CC`, a lighter colour on every cell
/// tint — at least 7:1 on all four (dock-polish task STEP 1).
pub fn dock_cell_muted() -> Hsla {
    Hsla::from(rgb(0xA8C6CC))
}

/// The cells' bar track: 6 px high, radius 3, `#12303A`. The SPEED cell's
/// empty track is the same colour.
pub fn dock_bar_track() -> Hsla {
    Hsla::from(rgb(0x12303A))
}

/// CONTEXT: tint `#0B0B16` — the same hue as `#1C1C3A`, darkened until its
/// largest channel is `0x16` (Neon over darkness, Juan 2026-12-24) — label
/// `#8FA8FF`.
pub fn dock_cell_context_tint() -> Hsla {
    Hsla::from(rgb(0x0B0B16))
}

/// CONTEXT's label colour: `#8FA8FF`.
pub fn dock_cell_context_color() -> Hsla {
    Hsla::from(rgb(0x8FA8FF))
}

/// The CONTEXT bar's gradient, left to right: cyan to magenta — the same
/// stops as the dock's top edge.
pub fn dock_context_bar_from() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// The CONTEXT bar's gradient, right stop: `#FF2E88`.
pub fn dock_context_bar_to() -> Hsla {
    Hsla::from(rgb(0xFF2E88))
}

/// The 2026-12-24 task: the CONTEXT cell's stacked bar — one colour per
/// kind of content, in the bar's segment order (files, thinking, actions,
/// yours, notes, rules).
pub fn dock_part_files() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// Thinking: `#9B5CFF`.
pub fn dock_part_thinking() -> Hsla {
    Hsla::from(rgb(0x9B5CFF))
}

/// Actions: `#FFD84D`.
pub fn dock_part_actions() -> Hsla {
    Hsla::from(rgb(0xFFD84D))
}

/// Yours: `#FF2E88`.
pub fn dock_part_yours() -> Hsla {
    Hsla::from(rgb(0xFF2E88))
}

/// Notes: `#39E58C`.
pub fn dock_part_notes() -> Hsla {
    Hsla::from(rgb(0x39E58C))
}

/// Rules: `#12909E`.
pub fn dock_part_rules() -> Hsla {
    Hsla::from(rgb(0x12909E))
}

/// SPEED: tint `#0D0916` — the same hue as `#241A3E`, darkened until its
/// largest channel is `0x16` (Neon over darkness, Juan 2026-12-24) — label
/// and newest column `#B9A8FF`; the older columns are `#7D63E0`.
pub fn dock_cell_speed_tint() -> Hsla {
    Hsla::from(rgb(0x0D0916))
}

/// SPEED's label colour and newest column: `#B9A8FF`.
pub fn dock_cell_speed_color() -> Hsla {
    Hsla::from(rgb(0xB9A8FF))
}

/// SPEED's older columns: `#7D63E0`.
pub fn dock_speed_column() -> Hsla {
    Hsla::from(rgb(0x7D63E0))
}

/// New dock step 2/3: the SPEED gauge's colours. The needle is the one red
/// on the dock (`#E0222A`); the average mark is amber (`#FFB347`, the same
/// amber as [`nn_amber`]); the rate and the odometer digits are the dock's
/// near-white ink (`#F2F6F7`).
pub fn gauge_needle() -> Hsla {
    Hsla::from(rgb(0xE0222A))
}

/// The gauge's average mark: `#FFB347`.
pub fn gauge_avg_mark() -> Hsla {
    Hsla::from(rgb(0xFFB347))
}

/// The gauge's rate and odometer text: `#F2F6F7`.
pub fn gauge_text() -> Hsla {
    Hsla::from(rgb(0xF2F6F7))
}

/// The second agent (B) of a two-agent turn: `#7E9CC0`, a saturated blue
/// grey, so B reads as its own colour and not as plain text.
pub fn agent_b_color() -> Hsla {
    Hsla::from(rgb(0x7E9CC0))
}

/// The two agents' colours of a two-agent turn — A first, B second — from
/// one shared source, so the places that draw them cannot differ: the
/// needles (`gauge.rs`, `needle_view.rs`), the dock's letters (`strip.rs`),
/// the yin-yang cell's ring fills and card names (`yinyang.rs`) and the
/// chat headers (`transcript.rs`). A is the single needle's red
/// ([`gauge_needle`]), B the second agent's blue grey ([`agent_b_color`]).
/// None of them uses `nn_cyan` or `nn_magenta`.
pub fn pair_needle_colors() -> (Hsla, Hsla) {
    (gauge_needle(), agent_b_color())
}

/// The odometer's thousands — its first three digits — in the app's cyan
/// ([`nn_cyan`], `--nn-cyan` `#22E4F2`); the last three keep [`gauge_text`].
pub fn gauge_thousands() -> Hsla {
    nn_cyan()
}

/// The dock's step segments at 22 x 6 px (window dock task STEP 3): the
/// first `filled` blocks cyan, the `current`-th magenta, the rest the dark
/// teal pending fill. `current` is `None` when the list is stale or done —
/// then no segment is magenta.
pub fn dock_segment_bar(filled: usize, current: Option<usize>, total: usize) -> impl IntoElement {
    let filled = filled.min(total);
    div()
        .flex()
        .flex_row()
        .gap(px(2.))
        .children((0..total).map(|i| {
            let color = if i < filled {
                dock_seg_done()
            } else if Some(i) == current {
                dock_seg_current()
            } else {
                dock_seg_pending()
            };
            div().w(px(22.)).h(px(6.)).bg(color)
        }))
}

// ---------------------------------------------------------------------------
// Effort colours and the start card
// (Rustia: a wide start box and one colour per effort, Juan 2026-12-24)
// ---------------------------------------------------------------------------

/// Low effort: `#22E4F2` — the same cyan the focus ring wears.
pub fn nn_effort_low() -> Hsla {
    Hsla::from(rgb(0x22E4F2))
}

/// High effort: `#FF5FA2`.
pub fn nn_effort_high() -> Hsla {
    Hsla::from(rgb(0xFF5FA2))
}

/// xHigh effort: `#FF7A3D`.
pub fn nn_effort_xhigh() -> Hsla {
    Hsla::from(rgb(0xFF7A3D))
}

/// The colour an effort value draws in — the effort button's text and caret
/// and its menu's choices. Each choice its own; any other value keeps the
/// control's pink of today ([`dock_control_pink_text`]).
pub fn nn_effort_color(effort: &str) -> Hsla {
    match effort {
        "low" => nn_effort_low(),
        "high" => nn_effort_high(),
        "xhigh" => nn_effort_xhigh(),
        _ => dock_control_pink_text(),
    }
}

/// The start card's fill (the empty session's composer card): `#02060A` at
/// alpha `0xEB` — the same near-black the dock's text box wears. The start
/// card keeps its own name so the two can drift apart.
pub fn nn_start_card_bg() -> Hsla {
    nn_hex(0x02060A, 0xEB)
}

/// The start card's resting border: `#124752`, the edge the dock's text box
/// wears.
pub fn nn_start_card_border() -> Hsla {
    Hsla::from(rgb(0x124752))
}

/// The start card's focused border: `#22E4F2` at alpha `0xB3` — while the
/// text box holds the focus.
pub fn nn_start_card_focus_border() -> Hsla {
    nn_hex(0x22E4F2, 0xB3)
}

/// The start card's focused shadow: `#22E4F2` at alpha `0x2E`, drawn as a
/// 14 px blur with no offset (composer.rs), over the card's black shadow.
pub fn nn_start_card_focus_glow() -> Hsla {
    nn_hex(0x22E4F2, 0x2E)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    // Explicit imports, no glob: `use super::*;` would pull theme.rs's
    // `use gpui::*;`, whose `test` macro shadows the built-in `#[test]`
    // inside its own expansion (see the note at the top of layout_test.rs).
    use super::{
        nn_accent, nn_accent_foreground, nn_amber, nn_bg, nn_card_solid, nn_cyan, nn_diff_add_bg,
        nn_diff_add_fg, nn_diff_del_bg, nn_diff_del_fg, nn_dim_ink, nn_effort_high, nn_effort_low,
        nn_effort_xhigh, nn_hud_label, nn_ink, nn_magenta, nn_start_card_bg, nn_table_head,
        register_embedded_fonts, dock_bg_top, dock_cell_context_color, dock_cell_context_tint,
        dock_cell_muted,
        dock_cell_speed_color, dock_cell_speed_tint, dock_send_bg, dock_stop_bg, dock_tag_bg,
        dock_tag_text, dock_textbox_bg, temp_color, DOSSIS_FAMILY, MONO,
    };
    use gpui::{font, px, rgb, FontWeight, Hsla, TextSystem};
    use std::sync::OnceLock;

    // Design task step 1: the embedded fonts. These need a real text system —
    // the noop one cannot shape text — so each test uses the platform's
    // headless text system, the same CosmicTextSystem the window gets (the
    // kit enables x11). Built once per process and shared.
    fn fonts() -> &'static TextSystem {
        static TS: OnceLock<TextSystem> = OnceLock::new();
        TS.get_or_init(|| {
            let ts = TextSystem::new(gpui_kit::platform::current_platform(true).text_system());
            register_embedded_fonts(&ts).expect("the embedded fonts must register");
            ts
        })
    }

    #[test]
    fn embedded_families_resolve_after_registration() {
        let ts = fonts();
        let dosis = ts
            .get_font_for_id(ts.resolve_font(&font(DOSSIS_FAMILY)))
            .map(|f| f.family.to_string());
        let mono = ts
            .get_font_for_id(ts.resolve_font(&font(MONO)))
            .map(|f| f.family.to_string());
        assert_eq!(dosis.as_deref(), Some(DOSSIS_FAMILY));
        assert_eq!(mono.as_deref(), Some(MONO));
    }

    #[test]
    fn dosis_weights_are_three_distinct_faces() {
        let ts = fonts();
        let at = |w| {
            let mut f = font(DOSSIS_FAMILY);
            f.weight = w;
            ts.resolve_font(&f)
        };
        let (medium, semibold, bold) = (
            at(FontWeight::MEDIUM),
            at(FontWeight::SEMIBOLD),
            at(FontWeight::BOLD),
        );
        // Three distinct font ids are three distinct faces: the instancer's
        // 500/600/700 instances, each picked by weight. (Weight 400 is not
        // embedded and snaps to the 500 face, so it is not tested here; and
        // `get_font_for_id` cannot confirm the weight because a 400 request
        // shares the 500 face's id and the cache returns an arbitrary key.)
        assert_ne!(medium, semibold, "Dosis 500 and 600 must be different faces");
        assert_ne!(semibold, bold, "Dosis 600 and 700 must be different faces");
        assert_ne!(medium, bold, "Dosis 500 and 700 must be different faces");
        // Each weight still resolves inside the Dosis family.
        for id in [medium, semibold, bold] {
            let f = ts.get_font_for_id(id).expect("resolved face");
            assert_eq!(f.family.to_string(), DOSSIS_FAMILY);
        }
    }

    #[test]
    fn dosis_covers_latin_extended_and_arrow() {
        let ts = fonts();
        let id = ts.resolve_font(&font(DOSSIS_FAMILY));
        for ch in ['á', 'é', 'í', 'ó', 'ú', 'ñ', '¿', '¡', '·', '→'] {
            assert!(
                ts.advance(id, px(17.), ch).is_ok(),
                "Dosis is missing {ch:?}"
            );
        }
    }

    #[test]
    fn jetbrains_mono_covers_every_marker() {
        let ts = fonts();
        let id = ts.resolve_font(&font(MONO));
        // The sidebar rows (sidebar task step 2) mark an aborted session
        // with the square, so it joins the covered set.
        for ch in ['✓', '✗', '▸', '▾', '▶', '⋯', '○', '■'] {
            assert!(
                ts.advance(id, px(13.), ch).is_ok(),
                "JetBrains Mono is missing {ch:?}"
            );
        }
    }

    /// HSL to sRGB channels in 0..=1, the input of the WCAG luminance.
    fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
        if s == 0.0 {
            return (l, l, l);
        }
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let channel = |t: f32| {
            let t = t.rem_euclid(1.0);
            if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 1.0 / 2.0 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            }
        };
        (channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0))
    }

    /// WCAG 2.1 relative luminance of an opaque colour.
    fn luminance(c: Hsla) -> f32 {
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = hsl_to_rgb(c.h, c.s, c.l);
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    /// WCAG 2.1 contrast ratio between two colours.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn accent_is_a_faint_tint() {
        // The inline-code tint must stay below 0.2 or it reads as a bar again.
        assert!(nn_accent().a < 0.2, "accent alpha is {}", nn_accent().a);
    }

    #[test]
    fn accent_foreground_reads_over_nn_bg() {
        let ratio = contrast(nn_accent_foreground(), nn_bg());
        assert!(
            ratio >= 4.5,
            "accent_foreground contrast is {:.2}:1",
            ratio
        );
    }

    // Piece 11: the file-changes card's diff colours. Each text colour must
    // read on the surface it sits on — its own tint and, for the counts in
    // the folded header, the base background. The 4.5:1 floor is the same one
    // the accent foreground guards.

    #[test]
    fn diff_added_text_reads_on_its_tint() {
        let ratio = contrast(nn_diff_add_fg(), nn_diff_add_bg());
        assert!(ratio >= 4.5, "added text on tint is {:.2}:1", ratio);
    }

    #[test]
    fn diff_removed_text_reads_on_its_tint() {
        let ratio = contrast(nn_diff_del_fg(), nn_diff_del_bg());
        assert!(ratio >= 4.5, "removed text on tint is {:.2}:1", ratio);
    }

    #[test]
    fn diff_counts_read_over_nn_bg() {
        // The folded header shows "+A" and "-R" over the window background.
        let add = contrast(nn_diff_add_fg(), nn_bg());
        let del = contrast(nn_diff_del_fg(), nn_bg());
        assert!(add >= 4.5, "added count over bg is {:.2}:1", add);
        assert!(del >= 4.5, "removed count over bg is {:.2}:1", del);
    }

    #[test]
    fn diff_context_reads_on_the_card() {
        // Context lines sit on the solid card fill, uncoloured.
        let ratio = contrast(nn_dim_ink(), nn_card_solid());
        assert!(ratio >= 4.5, "context text on card is {:.2}:1", ratio);
    }

    // Design task step 2: the HUD label colour and the dim ink the muted
    // rows use must read on the dark surfaces they sit on, at the 4.5:1
    // floor. The HUD label goes on the window background and the solid card;
    // the dim ink on the background (the reading panel is the same near-black
    // as nn_bg, design task step 3).
    #[test]
    fn hud_label_reads_on_the_surfaces_it_uses() {
        let on_bg = contrast(nn_hud_label(), nn_bg());
        let on_card = contrast(nn_hud_label(), nn_card_solid());
        assert!(on_bg >= 4.5, "hud label on bg is {:.2}:1", on_bg);
        assert!(
            on_card >= 4.5,
            "hud label on card is {:.2}:1",
            on_card
        );
    }

    #[test]
    fn dim_ink_reads_on_the_background() {
        // Tool/reasoning rows draw their name in the dim ink over the panel.
        let ratio = contrast(nn_dim_ink(), nn_bg());
        assert!(ratio >= 4.5, "dim ink on bg is {:.2}:1", ratio);
    }

    // Juan 2026-12-22: markdown tables. The body sits on the card colour and
    // the header is one step lighter. The head must really read as above the
    // body, and the table text must read on both surfaces.
    #[test]
    fn table_head_reads_as_one_step_above_the_body() {
        let body = luminance(nn_card_solid());
        let head = luminance(nn_table_head());
        assert!(
            head > body,
            "table head luminance {:.4} must exceed body {:.4}",
            head,
            body
        );
    }

    #[test]
    fn table_text_reads_on_both_table_surfaces() {
        // The body sits on the card colour and the header is one step lighter.
        let on_body = contrast(nn_ink(), nn_card_solid());
        let on_head = contrast(nn_ink(), nn_table_head());
        assert!(
            on_body >= 4.5,
            "table text on body is {:.2}:1",
            on_body
        );
        assert!(on_head >= 4.5, "table text on head is {:.2}:1", on_head);
    }

    // Window dock task STEP 3: every text colour the dock draws must read at
    // the 4.5:1 floor on the surface it sits on. The cells' surfaces are the
    // tint at the top of each cell's gradient (the gradient only darkens
    // towards #020609, so the tint is the worst case); the amber TIME values
    // sit on the TIME tint like any other value. Neon over darkness (Juan
    // 2026-12-24): Send and Stop inverted — the arrow and the square are
    // the neon colours on the near-black fills.
    #[test]
    fn dock_text_reads_at_the_contrast_floor() {
        let pairs: &[(&str, Hsla, Hsla)] = &[
            ("step tag text on tag", dock_tag_text(), dock_tag_bg()),
            ("Send arrow on Send", nn_cyan(), dock_send_bg()),
            ("Stop square on Stop", nn_magenta(), dock_stop_bg()),
            (
                "text box text",
                nn_ink(),
                dock_textbox_bg(),
            ),
            (
                "CONTEXT label",
                dock_cell_context_color(),
                dock_cell_context_tint(),
            ),
            (
                "SPEED label",
                dock_cell_speed_color(),
                dock_cell_speed_tint(),
            ),
            (
                "CONTEXT value",
                nn_ink(),
                dock_cell_context_tint(),
            ),
            (
                "SPEED value",
                nn_ink(),
                dock_cell_speed_tint(),
            ),
            (
                "amber on the dock background",
                nn_amber(),
                dock_bg_top(),
            ),
            (
                "CONTEXT muted",
                dock_cell_muted(),
                dock_cell_context_tint(),
            ),
            (
                "SPEED muted",
                dock_cell_muted(),
                dock_cell_speed_tint(),
            ),
        ];
        for (name, fg, bg) in pairs {
            let ratio = contrast(*fg, *bg);
            assert!(
                ratio >= 4.5,
                "{name} is {:.2}:1, below the 4.5:1 floor",
                ratio
            );
        }
    }

    /// dock-polish task STEP 1: the dock cells' detail line reads at 7:1 or
    /// better on every cell tint. The tint is the worst case — the cell's
    /// gradient only darkens towards `#020609` below it.
    #[test]
    fn dock_detail_line_clears_seven_to_one() {
        let pairs = [
            ("CONTEXT detail", dock_cell_muted(), dock_cell_context_tint()),
            ("SPEED detail", dock_cell_muted(), dock_cell_speed_tint()),
        ];
        for (name, fg, bg) in pairs {
            let ratio = contrast(fg, bg);
            assert!(
                ratio >= 7.0,
                "{name} is {:.2}:1 on its tint, below the 7:1 floor",
                ratio
            );
        }
    }

    // Rustia: one colour per effort (Juan 2026-12-24). The three effort
    // colours differ from each other, and each reads at the 4.5:1 floor on
    // the near-black the cards wear (#02060A). Hsla has no PartialEq, so
    // the distinctness compares the four channels.
    #[test]
    fn effort_colours_are_distinct_and_read_on_the_card() {
        // New dock step 1/3: the dock card is gone; the start card is the
        // near-black card that remains (#02060A at alpha 0xEB — the same
        // RGB as the dock card wore).
        let card = nn_start_card_bg();
        let key = |c: Hsla| (c.h, c.s, c.l, c.a);
        let (low, high, xhigh) = (nn_effort_low(), nn_effort_high(), nn_effort_xhigh());
        assert_ne!(key(low), key(high), "low and high effort colours are equal");
        assert_ne!(
            key(low), key(xhigh),
            "low and xhigh effort colours are equal"
        );
        assert_ne!(
            key(high), key(xhigh),
            "high and xhigh effort colours are equal"
        );
        for (name, colour) in [("low", low), ("high", high), ("xhigh", xhigh)] {
            let ratio = contrast(colour, card);
            assert!(
                ratio >= 4.5,
                "{name} effort is {:.2}:1 on #02060A, below the 4.5:1 floor",
                ratio
            );
        }
    }

    // Juan 2026-12-30: `temp_color` walks the stops linearly per RGB channel.
    // Hsla has no PartialEq, so equality compares the four channels; `rgb`
    // builds the expected colour from the same hex the stops use.
    #[test]
    fn temp_color_walks_the_stops() {
        let key = |c: Hsla| (c.h, c.s, c.l, c.a);
        let expect = |hex: u32| key(Hsla::from(rgb(hex)));
        // Below the first stop and above the last stop clamp.
        assert_eq!(key(temp_color(20)), expect(0x4DA3FF), "20 clamps cold");
        assert_eq!(key(temp_color(35)), expect(0x4DA3FF), "35 is the cold stop");
        assert_eq!(key(temp_color(82)), expect(0xFF3B30), "82 is the hot stop");
        assert_eq!(key(temp_color(95)), expect(0xFF3B30), "95 clamps hot");
        // 42 sits between the 35 and 50 stops, so it matches neither.
        let mid = key(temp_color(42));
        assert_ne!(mid, expect(0x4DA3FF), "42 equals the 35 stop colour");
        assert_ne!(mid, expect(0x5FD3C4), "42 equals the 50 stop colour");
    }
}
