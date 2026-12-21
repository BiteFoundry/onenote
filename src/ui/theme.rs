//! Semantic multi-depth color & style tokens for the Microsoft OneNote TUI.
//!
//! Embeds [`bitefoundry_theme::SemanticStyles`] via [`Deref`] for shared palette tokens and
//! style helpers, keeping OneNote-specific aliases, presence indicators, and HTML preview
//! bridging locally.

use std::{ops::Deref, path::Path};

use bitefoundry_theme::{
    BrandAccent, NamedThemeResolution, SemanticStyles, TerminalColorTier, ThemeTokens,
};
use ratatui::style::{Color, Style};

use crate::config::ThemePreset;

/// Native Microsoft OneNote Purple brand DNA overlay (`#7719AA` light / `#B565E8` dark).
///
/// Overlaid onto neutral transparent-canvas presets (`editorial-light`, `editorial-dark`,
/// `default`) via [`SemanticStyles::with_brand_accent`] while preserving full colored
/// themes (`midnight-dark`, `tokyo-night`, `catppuccin`, `nord`, etc.) verbatim.
pub const ONENOTE_BRAND: BrandAccent = BrandAccent {
    primary_light: Color::Rgb(0x77, 0x19, 0xAA),
    primary_dark: Color::Rgb(0xB5, 0x65, 0xE8),
    secondary_light: Color::Rgb(0x5B, 0x21, 0xB6),
    secondary_dark: Color::Rgb(0xD8, 0xB4, 0xFE),
    tertiary_light: Color::Rgb(0x86, 0x19, 0x8F),
    tertiary_dark: Color::Rgb(0xE8, 0x79, 0xF9),
    pill_fg_light: Color::Rgb(0x77, 0x19, 0xAA),
    pill_bg_light: Color::Rgb(0xF3, 0xE8, 0xFF),
    pill_fg_dark: Color::Rgb(0xD8, 0xB4, 0xFE),
    pill_bg_dark: Color::Rgb(0x3B, 0x1D, 0x54),
    pill_hover_fg_light: Color::Rgb(0xFF, 0xFF, 0xFF),
    pill_hover_bg_light: Color::Rgb(0x77, 0x19, 0xAA),
    pill_hover_fg_dark: Color::Rgb(0x1B, 0x10, 0x26),
    pill_hover_bg_dark: Color::Rgb(0xB5, 0x65, 0xE8),
    selected_fg_light: Color::Rgb(0x58, 0x1C, 0x87),
    selected_bg_light: Color::Rgb(0xF3, 0xE8, 0xFF),
    selected_fg_dark: Color::Rgb(0xF3, 0xE8, 0xFF),
    selected_bg_dark: Color::Rgb(0x3B, 0x1D, 0x54),
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub styles: SemanticStyles,
    // OneNote-specific surfaces & semantic accents
    pub bg_mention_me: Color,
    pub bg_reaction_me: Color,
    pub fg_mention_me: Color,
    pub own: Color,
    pub unread: Color,
    pub unread_divider: Color,
    pub reply: Color,
    pub date_separator: Color,
    pub toast: Color,
    // Legacy-compatible aliases used across TUI views/overlays
    pub fg: Color,
    pub muted: Color,
    pub code_bg: Color,
    pub subject: Color,
}

impl Deref for Theme {
    type Target = SemanticStyles;

    fn deref(&self) -> &Self::Target {
        &self.styles
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::midnight_dark()
    }
}

impl Theme {
    /// Builds a OneNote TUI `Theme` from shared `bitefoundry_theme::ThemeTokens` with
    /// [`ONENOTE_BRAND`] DNA attached via [`SemanticStyles::with_brand_accent`].
    pub fn from_tokens(t: &ThemeTokens) -> Self {
        let styles = SemanticStyles::with_brand_accent(t.clone(), ONENOTE_BRAND);
        let t = styles.tokens();
        let (fg_mention_me, bg_mention_me) = t.mention_colors();
        let bg_reaction_me = if t.no_color {
            Color::Reset
        } else if t.ansi16_only {
            Color::Blue
        } else if t.is_light {
            Color::Rgb(215, 231, 255)
        } else if t.is_terminal_inherit() {
            Color::Reset
        } else {
            Color::Rgb(36, 52, 77)
        };
        Self {
            bg_mention_me,
            bg_reaction_me,
            fg_mention_me,
            own: t.accent_soft,
            unread: t.tag_fg,
            unread_divider: t.error,
            reply: t.accent,
            date_separator: t.divider,
            toast: t.toast_color(),
            fg: t.fg_primary,
            muted: t.fg_muted,
            code_bg: t.bg_code,
            subject: t.accent_soft,
            styles,
        }
    }

    /// Projects this OneNote TUI `Theme` back into `bitefoundry_theme::ThemeTokens`
    /// for rendering shared components such as `bitefoundry_theme::draw_theme_picker`.
    pub fn to_tokens(&self) -> ThemeTokens {
        self.styles.tokens().clone()
    }

    /// Resolves the active `Theme` using precedence:
    /// 1. `NO_COLOR` environment variable (non-empty) -> `Theme::no_color()`
    /// 2. `cli_override` (`--theme <name>`)
    /// 3. `theme_name` (`config.toml` `theme_name` / `ONENOTE_THEME` / `BITEFOUNDRY_THEME`)
    /// 4. Legacy `preset` (`Theme::detect(preset)`)
    pub fn resolve_theme(
        preset: ThemePreset,
        theme_name: Option<&str>,
        cli_override: Option<&str>,
        config_dir: &Path,
    ) -> Self {
        Self::resolve_theme_with_env(
            preset,
            theme_name,
            cli_override,
            config_dir,
            bitefoundry_theme::is_no_color_env(),
            bitefoundry_theme::detect_terminal_tier(),
        )
    }

    pub(crate) fn resolve_theme_with_env(
        preset: ThemePreset,
        theme_name: Option<&str>,
        cli_override: Option<&str>,
        config_dir: &Path,
        no_color_env: bool,
        tier: TerminalColorTier,
    ) -> Self {
        match bitefoundry_theme::resolve_named_theme_with_no_color(
            cli_override,
            theme_name,
            config_dir,
            no_color_env,
        ) {
            NamedThemeResolution::NoColor => Self::no_color(),
            NamedThemeResolution::Auto => {
                Self::detect_with_env(ThemePreset::Auto, no_color_env, tier)
            }
            NamedThemeResolution::Resolved(tokens) => Self::from_tokens(&tokens),
            NamedThemeResolution::Unresolved => Self::detect_with_env(preset, no_color_env, tier),
        }
    }

    /// Maps a legacy `ThemePreset` to its canonical `bitefoundry-theme` identifier.
    pub fn preset_to_theme_id(preset: ThemePreset) -> &'static str {
        match preset {
            ThemePreset::Auto | ThemePreset::Dark => "midnight-dark",
            ThemePreset::Light => "daylight-light",
            ThemePreset::Ansi256 => "ansi256",
            ThemePreset::Ansi16 => "ansi16",
            ThemePreset::NoColor => "no-color",
        }
    }

    /// Human-readable label for the active color theme (shown in Settings).
    /// Returns `preset.label()` unchanged when neither `cli_override` nor `theme_name` is set.
    pub fn theme_display_label(
        preset: ThemePreset,
        theme_name: Option<&str>,
        cli_override: Option<&str>,
    ) -> String {
        let effective = cli_override
            .or(theme_name)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match effective {
            Some(raw) => bitefoundry_theme::display_label_for(raw),
            None => preset.label().to_string(),
        }
    }

    /// Detects terminal color capabilities when `preset == ThemePreset::Auto`, or applies explicit preset.
    pub fn detect(preset: ThemePreset) -> Self {
        Self::detect_with_env(
            preset,
            bitefoundry_theme::is_no_color_env(),
            bitefoundry_theme::detect_terminal_tier(),
        )
    }

    pub(crate) fn detect_with_env(
        preset: ThemePreset,
        no_color_env: bool,
        tier: TerminalColorTier,
    ) -> Self {
        if no_color_env {
            return Self::no_color();
        }
        match preset {
            ThemePreset::Dark => Self::midnight_dark(),
            ThemePreset::Light => Self::daylight_light(),
            ThemePreset::Ansi256 => Self::ansi256(),
            ThemePreset::Ansi16 => Self::ansi16(),
            ThemePreset::NoColor => Self::no_color(),
            ThemePreset::Auto => match tier {
                TerminalColorTier::TrueColor => Self::midnight_dark(),
                TerminalColorTier::Ansi256 => Self::ansi256(),
                TerminalColorTier::Ansi16 => Self::ansi16(),
                TerminalColorTier::NoColor => Self::no_color(),
            },
        }
    }

    pub fn midnight_dark() -> Self {
        let mut theme =
            Self::from_tokens(&bitefoundry_theme::midnight_dark().with_transparent_canvas());
        theme.own = Color::Rgb(125, 207, 255);
        theme.bg_reaction_me = Color::Rgb(36, 52, 77);
        theme
    }

    pub fn daylight_light() -> Self {
        let mut theme =
            Self::from_tokens(&bitefoundry_theme::daylight_light().with_transparent_canvas());
        theme.own = Color::Rgb(11, 114, 133);
        theme.unread = Color::Rgb(103, 65, 217);
        theme.unread_divider = Color::Rgb(224, 49, 49);
        theme.bg_reaction_me = Color::Rgb(215, 231, 255);
        theme
    }

    pub fn ansi256() -> Self {
        let mut theme = Self::from_tokens(&bitefoundry_theme::ansi256());
        theme.own = Color::Indexed(81);
        theme.reply = Color::Indexed(75);
        theme.bg_mention_me = Color::Indexed(58);
        theme.bg_reaction_me = Color::Indexed(24);
        theme.fg_mention_me = Color::Indexed(221);
        theme
    }

    pub fn ansi16() -> Self {
        let mut theme = Self::from_tokens(&bitefoundry_theme::ansi16());
        theme.reply = Color::Blue;
        theme
    }

    pub fn no_color() -> Self {
        Self::from_tokens(&bitefoundry_theme::no_color())
    }

    /// Non-destructive selection style: tints background without clobbering child span foreground colors.
    pub fn selection(&self) -> Style {
        self.styles.row_selection_style()
    }

    /// Maps Microsoft Graph presence availability to a colorblind-safe glyph and color.
    pub fn presence_indicator(&self, availability: Option<&str>) -> (&'static str, Color) {
        match availability {
            Some("Available" | "AvailableIdle") => ("●", self.success),
            Some("Busy" | "BusyIdle") => ("●", self.error),
            Some("DoNotDisturb") => ("⊘", self.error),
            Some("Away" | "BeRightBack") => ("◐", self.warning),
            _ => ("○", self.fg_muted),
        }
    }

    /// Converts this TUI theme into a `bitefoundry_html::HtmlTheme` for interactive HTML previews.
    pub fn to_html_theme(&self) -> bitefoundry_html::HtmlTheme {
        if self.no_color {
            return bitefoundry_html::HtmlTheme::no_color();
        }
        let is_light = self.is_light;
        bitefoundry_html::HtmlTheme {
            text: self.fg_primary,
            muted: self.fg_muted,
            heading: self.accent_soft,
            accent: self.accent,
            link: self.accent,
            code_fg: self.code_fg,
            code_bg: self.code_bg,
            quote_border: self.border,
            border: self.border,
            control_fg: self.fg_primary,
            control_bg: self.bg_selected,
            focus_fg: if self.ansi16_only {
                Color::Reset
            } else if is_light {
                Color::White
            } else {
                self.bg_header
            },
            focus_bg: if self.ansi16_only {
                Color::Reset
            } else {
                self.accent
            },
            raw_tag: self.accent,
            raw_attr: self.warning,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn author_colors_are_stable_and_empty_safe() {
        let theme = Theme::default();
        assert_eq!(
            theme.author("alice@contoso.com"),
            theme.author("alice@contoso.com")
        );
        let _ = theme.author("");
    }

    #[test]
    fn presence_indicators_map_teams_states_with_accessible_glyphs() {
        let theme = Theme::default();
        assert_eq!(
            theme.presence_indicator(Some("Available")),
            ("●", theme.success)
        );
        assert_eq!(theme.presence_indicator(Some("Busy")), ("●", theme.error));
        assert_eq!(
            theme.presence_indicator(Some("DoNotDisturb")),
            ("⊘", theme.error)
        );
        assert_eq!(theme.presence_indicator(Some("Away")), ("◐", theme.warning));
        assert_eq!(
            theme.presence_indicator(Some("Offline")),
            ("○", theme.fg_muted)
        );
        assert_eq!(theme.presence_indicator(None), ("○", theme.fg_muted));
    }

    #[test]
    fn selection_preserves_child_foreground_and_border_uses_accents() {
        let theme = Theme::default();
        assert_eq!(theme.selection().fg, None);
        assert_eq!(theme.selection().bg, Some(theme.bg_selected));
        assert_ne!(theme.border_style(true).fg, theme.border_style(false).fg);
    }

    #[test]
    fn presets_construct_cleanly() {
        let detect = |preset| Theme::detect_with_env(preset, false, TerminalColorTier::TrueColor);
        assert!(!detect(ThemePreset::Dark).no_color);
        assert!(!detect(ThemePreset::Light).no_color);
        assert!(!detect(ThemePreset::Ansi256).no_color);
        assert!(detect(ThemePreset::Ansi16).ansi16_only);
        assert!(detect(ThemePreset::NoColor).no_color);
        assert!(
            Theme::detect_with_env(ThemePreset::Dark, true, TerminalColorTier::TrueColor).no_color
        );
    }

    #[test]
    fn from_tokens_and_to_tokens_round_trip_core_roles_and_flags() {
        let nord_tokens = bitefoundry_theme::nord();
        let nord_theme = Theme::from_tokens(&nord_tokens);
        assert!(!nord_theme.is_light);
        assert!(!nord_theme.no_color);
        assert_eq!(nord_theme.accent, nord_tokens.accent);
        assert_eq!(nord_theme.bg_sidebar, nord_tokens.bg_sidebar);
        assert_eq!(nord_theme.fg_primary, nord_tokens.fg_primary);
        assert_eq!(nord_theme.author_palette, nord_tokens.author_palette);
        let projected = nord_theme.to_tokens();
        assert_eq!(projected.accent, nord_tokens.accent);
        assert_eq!(projected.bg_elevated, nord_tokens.bg_elevated);
        assert_eq!(projected.fg_primary, nord_tokens.fg_primary);
        assert!(!projected.is_light);

        // Light theme (warm-paper) propagates is_light into Theme and HtmlTheme
        let paper = Theme::from_tokens(&bitefoundry_theme::warm_paper());
        assert!(paper.is_light);
        assert_eq!(paper.to_html_theme().focus_fg, Color::White);

        // Terminal inherit `default` preserves Color::Reset surfaces & primary fg
        let term_default = Theme::from_tokens(&bitefoundry_theme::terminal_default());
        assert!(!term_default.no_color);
        assert_eq!(term_default.bg_canvas, Color::Reset);
        assert_eq!(term_default.bg_sidebar, Color::Reset);
        assert_eq!(term_default.fg_primary, Color::Reset);
    }

    #[test]
    fn resolve_theme_handles_builtin_default_custom_toml_cli_override_and_no_color() {
        let _lock = crate::config::TEST_ENV_LOCK.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let themes_dir = dir.path().join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        std::fs::write(
            themes_dir.join("onenote-sunset.toml"),
            "name = \"OneNote Sunset\"\nbase = \"dracula\"\naccent = \"#ff6600\"\n",
        )
        .unwrap();

        {
            let _guard = crate::config::EnvVarGuard::set(&[("NO_COLOR", None)]);

            // Built-in theme by canonical name and alias
            let cat = Theme::resolve_theme(
                ThemePreset::Dark,
                Some("catppuccin-mocha"),
                None,
                dir.path(),
            );
            assert_eq!(cat.accent, bitefoundry_theme::catppuccin_mocha().accent);

            // Terminal inherit (`default`)
            let term = Theme::resolve_theme(ThemePreset::Dark, None, Some("default"), dir.path());
            assert!(!term.no_color);
            assert_eq!(term.bg_canvas, Color::Reset);
            assert_eq!(term.bg_sidebar, Color::Reset);
            assert_eq!(term.fg_primary, Color::Reset);

            // Custom drop-in .toml from `<config_dir>/themes/`
            let custom =
                Theme::resolve_theme(ThemePreset::Dark, Some("onenote-sunset"), None, dir.path());
            assert_eq!(custom.accent, Color::Rgb(255, 102, 0));
            assert_eq!(custom.error, bitefoundry_theme::dracula().error);

            // CLI `--theme` override takes precedence over persisted `theme_name` & `preset`
            let overridden = Theme::resolve_theme(
                ThemePreset::Light,
                Some("onenote-sunset"),
                Some("tokyo-night"),
                dir.path(),
            );
            assert_eq!(overridden.accent, bitefoundry_theme::tokyo_night().accent);

            // Legacy ThemePreset fallback when both theme_name and cli_override are None
            let legacy_light = Theme::resolve_theme(ThemePreset::Light, None, None, dir.path());
            assert_eq!(legacy_light, Theme::daylight_light());
            let legacy_dark = Theme::resolve_theme(ThemePreset::Dark, None, None, dir.path());
            assert_eq!(legacy_dark, Theme::midnight_dark());
        }

        // `NO_COLOR` overrides everything (CLI, config, and preset)
        {
            let _guard = crate::config::EnvVarGuard::set(&[("NO_COLOR", Some("1"))]);
            let mono =
                Theme::resolve_theme(ThemePreset::Dark, Some("nord"), Some("dracula"), dir.path());
            assert!(mono.no_color);
            assert_eq!(mono, Theme::no_color());
        }
    }

    #[test]
    fn theme_display_label_preserves_legacy_preset_label_and_formats_named_themes() {
        assert_eq!(
            Theme::theme_display_label(ThemePreset::Dark, None, None),
            "Midnight Dark"
        );
        assert_eq!(
            Theme::theme_display_label(ThemePreset::Dark, Some("catppuccin-mocha"), None),
            "Catppuccin Mocha"
        );
        assert_eq!(
            Theme::theme_display_label(
                ThemePreset::Dark,
                Some("catppuccin-mocha"),
                Some("default"),
            ),
            "Default (Terminal)"
        );
        assert_eq!(
            Theme::theme_display_label(ThemePreset::Auto, Some("custom-sunset"), None),
            "custom-sunset"
        );
    }

    #[test]
    fn onenote_brand_accent_overlays_neutral_presets_and_preserves_colored_palettes() {
        let ed_light = Theme::from_tokens(&bitefoundry_theme::editorial_light());
        assert_eq!(ed_light.brand_accent(), Some(&ONENOTE_BRAND));
        assert_eq!(ed_light.accent, Color::Rgb(0x77, 0x19, 0xAA));
        assert_eq!(ed_light.border_focus, Color::Rgb(0x77, 0x19, 0xAA));
        assert_eq!(
            ed_light.brand_pill_style(false).fg,
            Some(ONENOTE_BRAND.pill_fg_light)
        );

        let ed_dark = Theme::from_tokens(&bitefoundry_theme::editorial_dark());
        assert_eq!(ed_dark.brand_accent(), Some(&ONENOTE_BRAND));
        assert_eq!(ed_dark.accent, Color::Rgb(0xB5, 0x65, 0xE8));
        assert_eq!(ed_dark.border_focus, Color::Rgb(0xB5, 0x65, 0xE8));
        assert_eq!(
            ed_dark.brand_pill_style(false).fg,
            Some(ONENOTE_BRAND.pill_fg_dark)
        );

        // Colored palette keeps its own accent while carrying OneNote brand DNA
        let nord_raw = bitefoundry_theme::nord();
        let nord = Theme::from_tokens(&nord_raw);
        assert_eq!(nord.brand_accent(), Some(&ONENOTE_BRAND));
        assert_eq!(nord.accent, nord_raw.accent);

        // NO_COLOR remains completely uncolored
        let mono = Theme::no_color();
        assert!(mono.no_color);
        assert_eq!(mono.accent, Color::Reset);
    }
}
