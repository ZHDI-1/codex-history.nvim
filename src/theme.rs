//! Gruvbox palettes and interactive terminal theme resolution.

use std::{fs, io::IsTerminal, path::Path};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use ratatui::style::Color;
use serde_json::Value;
use terminal_colorsaurus::{QueryOptions, ThemeMode};

/// Startup theme selection for the interactive terminal browser.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum ThemeChoice {
    /// Detect the terminal background once at startup.
    #[default]
    Auto,
    /// Always use Gruvbox dark.
    Dark,
    /// Always use Gruvbox light.
    Light,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeVariant {
    Dark,
    Light,
}

/// Semantic colors shared by every terminal UI screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Palette {
    pub foreground: Color,
    pub background: Color,
    pub muted: Color,
    pub border: Color,
    pub selection_bg: Color,
    pub selection_fg: Color,
    pub accent: Color,
    pub accent_fg: Color,
    pub search_bg: Color,
    pub search_fg: Color,
    pub user: Color,
    pub answer: Color,
    pub commentary: Color,
    pub reasoning: Color,
    pub tool_call: Color,
    pub tool_result: Color,
    pub system: Color,
    pub error: Color,
}

impl Palette {
    /// Official Gruvbox medium-contrast dark colors.
    pub fn gruvbox_dark() -> Self {
        Self {
            foreground: rgb(0xebdbb2),
            background: rgb(0x282828),
            muted: rgb(0x928374),
            border: rgb(0x504945),
            selection_bg: rgb(0x504945),
            selection_fg: rgb(0xebdbb2),
            accent: rgb(0xfabd2f),
            accent_fg: rgb(0x282828),
            search_bg: rgb(0xfe8019),
            search_fg: rgb(0x282828),
            user: rgb(0xfabd2f),
            answer: rgb(0xb8bb26),
            commentary: rgb(0x83a598),
            reasoning: rgb(0xd3869b),
            tool_call: rgb(0x8ec07c),
            tool_result: rgb(0xebdbb2),
            system: rgb(0x928374),
            error: rgb(0xfb4934),
        }
    }

    /// Official Gruvbox medium-contrast light colors.
    pub fn gruvbox_light() -> Self {
        Self {
            foreground: rgb(0x3c3836),
            background: rgb(0xfbf1c7),
            muted: rgb(0x7c6f64),
            border: rgb(0xd5c4a1),
            selection_bg: rgb(0xd5c4a1),
            selection_fg: rgb(0x3c3836),
            accent: rgb(0x076678),
            accent_fg: rgb(0xfbf1c7),
            search_bg: rgb(0xaf3a03),
            search_fg: rgb(0xfbf1c7),
            user: rgb(0xaf3a03),
            answer: rgb(0x79740e),
            commentary: rgb(0x076678),
            reasoning: rgb(0x8f3f71),
            tool_call: rgb(0x427b58),
            tool_result: rgb(0x3c3836),
            system: rgb(0x7c6f64),
            error: rgb(0x9d0006),
        }
    }

    pub fn for_variant(variant: ThemeVariant) -> Self {
        match variant {
            ThemeVariant::Dark => Self::gruvbox_dark(),
            ThemeVariant::Light => Self::gruvbox_light(),
        }
    }
}

fn rgb(value: u32) -> Color {
    Color::Rgb(
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    )
}

/// Resolve the interactive palette. Forced modes never invoke terminal detection.
pub fn resolve(choice: ThemeChoice, theme_file: Option<&Path>) -> Result<Palette> {
    let is_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let colorfgbg = std::env::var("COLORFGBG").ok();
    resolve_with(
        choice,
        theme_file,
        is_tty,
        colorfgbg.as_deref(),
        detect_terminal_variant,
    )
}

/// Injectable resolver used to keep startup precedence and fallbacks testable.
pub fn resolve_with<F>(
    choice: ThemeChoice,
    theme_file: Option<&Path>,
    is_tty: bool,
    colorfgbg: Option<&str>,
    detector: F,
) -> Result<Palette>
where
    F: FnOnce() -> Option<ThemeVariant>,
{
    let variant = match choice {
        ThemeChoice::Dark => ThemeVariant::Dark,
        ThemeChoice::Light => ThemeVariant::Light,
        ThemeChoice::Auto => {
            let detected = is_tty.then(detector).flatten();
            detected
                .or_else(|| colorfgbg.and_then(colorfgbg_variant))
                .unwrap_or(ThemeVariant::Dark)
        }
    };
    let mut palette = Palette::for_variant(variant);
    if let Some(path) = theme_file {
        apply_theme_file(&mut palette, variant, path)?;
    }
    Ok(palette)
}

fn detect_terminal_variant() -> Option<ThemeVariant> {
    let mut options = QueryOptions::default();
    options.timeout = std::time::Duration::from_secs(1);
    match terminal_colorsaurus::theme_mode(options).ok()? {
        ThemeMode::Dark => Some(ThemeVariant::Dark),
        ThemeMode::Light => Some(ThemeVariant::Light),
    }
}

/// Parse the last COLORFGBG component as an ANSI/xterm color index.
pub fn colorfgbg_variant(value: &str) -> Option<ThemeVariant> {
    let index = value
        .split([';', ':'])
        .next_back()?
        .trim()
        .parse::<u8>()
        .ok()?;
    let (r, g, b) = xterm_rgb(index);
    // ITU-R BT.601 luma is sufficient for a terminal background hint.
    let luma = 299_u32 * r as u32 + 587_u32 * g as u32 + 114_u32 * b as u32;
    Some(if luma >= 128_000 {
        ThemeVariant::Light
    } else {
        ThemeVariant::Dark
    })
}

fn xterm_rgb(index: u8) -> (u8, u8, u8) {
    const ANSI: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (128, 0, 0),
        (0, 128, 0),
        (128, 128, 0),
        (0, 0, 128),
        (128, 0, 128),
        (0, 128, 128),
        (192, 192, 192),
        (128, 128, 128),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (0, 0, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let offset = index - 16;
            (
                LEVELS[(offset / 36) as usize],
                LEVELS[((offset % 36) / 6) as usize],
                LEVELS[(offset % 6) as usize],
            )
        }
        232..=255 => {
            let gray = 8 + 10 * (index - 232);
            (gray, gray, gray)
        }
    }
}

fn apply_theme_file(palette: &mut Palette, variant: ThemeVariant, path: &Path) -> Result<()> {
    let source =
        fs::read_to_string(path).with_context(|| format!("read theme file {}", path.display()))?;
    let value: Value = serde_json::from_str(&source)
        .with_context(|| format!("parse theme file {} as JSON", path.display()))?;
    let root = value.as_object().ok_or_else(|| {
        anyhow::anyhow!(
            "theme file {} must contain a JSON object with common, dark, and/or light objects",
            path.display()
        )
    })?;
    for (key, value) in root {
        if !matches!(key.as_str(), "common" | "dark" | "light") {
            bail!(
                "unknown theme section `{key}` in {}; expected common, dark, or light",
                path.display()
            );
        }
        // Validate every variant, not only the selected one, so a typo cannot
        // remain hidden until the terminal background changes.
        let mut validation_palette = *palette;
        apply_overrides(&mut validation_palette, key, value, path)?;
    }
    if let Some(common) = root.get("common") {
        apply_overrides(palette, "common", common, path)?;
    }
    let section = match variant {
        ThemeVariant::Dark => "dark",
        ThemeVariant::Light => "light",
    };
    if let Some(overrides) = root.get(section) {
        apply_overrides(palette, section, overrides, path)?;
    }
    Ok(())
}

fn apply_overrides(palette: &mut Palette, section: &str, value: &Value, path: &Path) -> Result<()> {
    let colors = value.as_object().ok_or_else(|| {
        anyhow::anyhow!(
            "theme section `{section}` in {} must be a JSON object",
            path.display()
        )
    })?;
    for (role, value) in colors {
        let text = value.as_str().ok_or_else(|| {
            anyhow::anyhow!(
                "theme color `{section}.{role}` in {} must be a string like #83a598",
                path.display()
            )
        })?;
        let color = parse_hex(text).with_context(|| {
            format!(
                "invalid theme color `{section}.{role}` in {}",
                path.display()
            )
        })?;
        set_role(palette, role, color)
            .with_context(|| format!("in theme section `{section}` in {}", path.display()))?;
    }
    Ok(())
}

fn parse_hex(value: &str) -> Result<Color> {
    if value.len() != 7
        || !value.starts_with('#')
        || !value[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("expected exactly #RRGGBB, got `{value}`");
    }
    let number = u32::from_str_radix(&value[1..], 16)?;
    Ok(rgb(number))
}

fn set_role(palette: &mut Palette, role: &str, color: Color) -> Result<()> {
    let slot = match role {
        "foreground" => &mut palette.foreground,
        "background" => &mut palette.background,
        "muted" => &mut palette.muted,
        "border" => &mut palette.border,
        "selection_bg" => &mut palette.selection_bg,
        "selection_fg" => &mut palette.selection_fg,
        "accent" => &mut palette.accent,
        "accent_fg" => &mut palette.accent_fg,
        "search_bg" => &mut palette.search_bg,
        "search_fg" => &mut palette.search_fg,
        "user" => &mut palette.user,
        "answer" => &mut palette.answer,
        "commentary" => &mut palette.commentary,
        "reasoning" => &mut palette.reasoning,
        "tool_call" => &mut palette.tool_call,
        "tool_result" => &mut palette.tool_result,
        "system" => &mut palette.system,
        "error" => &mut palette.error,
        _ => bail!(
            "unknown theme role `{role}`; supported roles: foreground, background, muted, border, selection_bg, selection_fg, accent, accent_fg, search_bg, search_fg, user, answer, commentary, reasoning, tool_call, tool_result, system, error"
        ),
    };
    *slot = color;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs};

    use super::*;

    #[test]
    fn forced_modes_bypass_detection() {
        let called = Cell::new(false);
        let palette = resolve_with(ThemeChoice::Light, None, true, Some("15;0"), || {
            called.set(true);
            Some(ThemeVariant::Dark)
        })
        .unwrap();
        assert_eq!(palette, Palette::gruvbox_light());
        assert!(!called.get());
    }

    #[test]
    fn auto_prefers_detector_then_environment_then_dark() {
        assert_eq!(
            resolve_with(ThemeChoice::Auto, None, true, Some("0;15"), || Some(
                ThemeVariant::Dark
            ))
            .unwrap(),
            Palette::gruvbox_dark()
        );
        assert_eq!(
            resolve_with(ThemeChoice::Auto, None, true, Some("0;0"), || Some(
                ThemeVariant::Light
            ))
            .unwrap(),
            Palette::gruvbox_light()
        );
        assert_eq!(
            resolve_with(ThemeChoice::Auto, None, true, Some("0;15"), || None).unwrap(),
            Palette::gruvbox_light()
        );
        assert_eq!(
            resolve_with(ThemeChoice::Auto, None, false, Some("0;231"), || panic!(
                "non-TTY detector called"
            ))
            .unwrap(),
            Palette::gruvbox_light()
        );
        assert_eq!(
            resolve_with(ThemeChoice::Auto, None, true, None, || None).unwrap(),
            Palette::gruvbox_dark()
        );
        assert_eq!(
            resolve_with(ThemeChoice::Auto, None, false, Some("invalid"), || panic!(
                "non-TTY detector called"
            ))
            .unwrap(),
            Palette::gruvbox_dark()
        );
    }

    #[test]
    fn colorfgbg_uses_last_component_and_xterm_256_colors() {
        assert_eq!(colorfgbg_variant("15;0"), Some(ThemeVariant::Dark));
        assert_eq!(colorfgbg_variant("0;15"), Some(ThemeVariant::Light));
        assert_eq!(colorfgbg_variant("0:16"), Some(ThemeVariant::Dark));
        assert_eq!(colorfgbg_variant("0;231"), Some(ThemeVariant::Light));
        assert_eq!(colorfgbg_variant("0;232"), Some(ThemeVariant::Dark));
        assert_eq!(colorfgbg_variant(""), None);
        assert_eq!(colorfgbg_variant("0;256"), None);
    }

    #[test]
    fn custom_common_then_variant_overrides_are_applied() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("theme.json");
        fs::write(
            &path,
            r##"{"common":{"accent":"#112233"},"dark":{"user":"#445566"},"light":{"user":"#778899"}}"##,
        )
        .unwrap();
        let dark = resolve_with(ThemeChoice::Dark, Some(&path), true, None, || panic!()).unwrap();
        assert_eq!(dark.accent, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(dark.user, Color::Rgb(0x44, 0x55, 0x66));
        let light = resolve_with(ThemeChoice::Light, Some(&path), true, None, || panic!()).unwrap();
        assert_eq!(light.user, Color::Rgb(0x77, 0x88, 0x99));
    }

    #[test]
    fn custom_file_rejects_unknown_keys_and_invalid_hex() {
        for (json, needle) in [
            (r##"{"drak":{}}"##, "unknown theme section `drak`"),
            (
                r##"{"dark":{"acccent":"#ffffff"}}"##,
                "unknown theme role `acccent`",
            ),
            (
                r##"{"dark":{"accent":"blue"}}"##,
                "expected exactly #RRGGBB",
            ),
            (
                r##"{"light":{"acccent":"#ffffff"}}"##,
                "unknown theme role `acccent`",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("theme.json");
            fs::write(&path, json).unwrap();
            let error =
                resolve_with(ThemeChoice::Dark, Some(&path), true, None, || panic!()).unwrap_err();
            assert!(format!("{error:#}").contains(needle), "{error:#}");
        }
    }
}
