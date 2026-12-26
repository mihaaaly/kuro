//! Built-in color themes with truecolor/256/16-color fallbacks.

use std::collections::BTreeMap;

use ratatui::style::Color;

/// Terminal color capability used when resolving RGB theme colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    TrueColor,
    Indexed256,
    Ansi16,
}

impl ColorDepth {
    /// Detects the terminal color capability from `COLORTERM` and `TERM`.
    pub fn detect() -> Self {
        Self::from_env(
            std::env::var("COLORTERM").ok().as_deref(),
            std::env::var("TERM").ok().as_deref(),
        )
    }

    /// Pure detection helper (kept testable without mutating the env).
    pub fn from_env(colorterm: Option<&str>, term: Option<&str>) -> Self {
        if let Some(value) = colorterm {
            let lower = value.to_ascii_lowercase();
            if lower.contains("truecolor") || lower.contains("24bit") {
                return Self::TrueColor;
            }
        }
        if let Some(value) = term {
            let lower = value.to_ascii_lowercase();
            if lower.contains("truecolor") || lower.contains("direct") {
                return Self::TrueColor;
            }
            if lower.contains("256color") {
                return Self::Indexed256;
            }
        }
        Self::Ansi16
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::detect()),
            "truecolor" | "24bit" | "24-bit" | "rgb" => Ok(Self::TrueColor),
            "256" | "256color" | "256-color" => Ok(Self::Indexed256),
            "16" | "16color" | "16-color" | "ansi" | "ansi16" => Ok(Self::Ansi16),
            other => Err(format!(
                "unknown theme depth '{other}' (expected auto, truecolor, 256, or 16)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeColor {
    Named(Color),
    Rgb(u8, u8, u8),
}

impl ThemeColor {
    fn resolve(self, depth: ColorDepth) -> Color {
        match self {
            Self::Named(color) => color,
            Self::Rgb(r, g, b) => match depth {
                ColorDepth::TrueColor => Color::Rgb(r, g, b),
                ColorDepth::Indexed256 => Color::Indexed(nearest_256(r, g, b)),
                ColorDepth::Ansi16 => nearest_16(r, g, b),
            },
        }
    }
}

/// Resolved UI theme. All fields are plain ratatui colors so rendering can
/// stay allocation-free and copy the theme cheaply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub accent: Color,
    pub directory: Color,
    pub mark: Color,
    pub match_highlight: Color,
    pub error: Color,
    pub warning: Color,
    pub success: Color,
    pub muted: Color,
    pub border: Color,
    pub status_fg: Color,
    pub status_bg: Color,
    pub tab_active_fg: Color,
    pub tab_active_bg: Color,
    pub on_accent: Color,
    pub depth: ColorDepth,
}

impl Default for Theme {
    fn default() -> Self {
        built_in("default", ColorDepth::Ansi16, &BTreeMap::new()).expect("default theme is valid")
    }
}

/// Built-in palette names shown in config errors/help.
pub const BUILTIN_THEMES: &[&str] = &["default", "dark", "light", "high-contrast", "solarized"];

/// Role names accepted under `[theme.colors]`.
pub const THEME_ROLES: &[&str] = &[
    "accent",
    "directory",
    "mark",
    "match",
    "error",
    "warning",
    "success",
    "muted",
    "border",
    "status_fg",
    "status_bg",
    "tab_active_fg",
    "tab_active_bg",
    "on_accent",
];

/// Builds a resolved theme from a built-in palette plus role overrides.
pub fn built_in(
    name: &str,
    depth: ColorDepth,
    overrides: &BTreeMap<String, String>,
) -> Result<Theme, String> {
    let mut roles: BTreeMap<&'static str, ThemeColor> = match name.to_ascii_lowercase().as_str() {
        "default" | "dark" => default_palette(),
        "light" => light_palette(),
        "high-contrast" | "high_contrast" => high_contrast_palette(),
        "solarized" | "solarized-dark" => solarized_palette(),
        other => {
            return Err(format!(
                "unknown theme '{other}' (built-in themes: {})",
                BUILTIN_THEMES.join(", ")
            ));
        }
    };

    for (role, value) in overrides {
        let Some(slot) = roles.get_mut(role.as_str()) else {
            return Err(format!(
                "unknown theme color role '{role}' (expected one of: {})",
                THEME_ROLES.join(", ")
            ));
        };
        *slot = parse_theme_color(value)?;
    }

    Ok(Theme {
        accent: roles["accent"].resolve(depth),
        directory: roles["directory"].resolve(depth),
        mark: roles["mark"].resolve(depth),
        match_highlight: roles["match"].resolve(depth),
        error: roles["error"].resolve(depth),
        warning: roles["warning"].resolve(depth),
        success: roles["success"].resolve(depth),
        muted: roles["muted"].resolve(depth),
        border: roles["border"].resolve(depth),
        status_fg: roles["status_fg"].resolve(depth),
        status_bg: roles["status_bg"].resolve(depth),
        tab_active_fg: roles["tab_active_fg"].resolve(depth),
        tab_active_bg: roles["tab_active_bg"].resolve(depth),
        on_accent: roles["on_accent"].resolve(depth),
        depth,
    })
}

fn default_palette() -> BTreeMap<&'static str, ThemeColor> {
    use Color::*;
    BTreeMap::from([
        ("accent", ThemeColor::Named(Cyan)),
        ("directory", ThemeColor::Named(Blue)),
        ("mark", ThemeColor::Named(Yellow)),
        ("match", ThemeColor::Named(Yellow)),
        ("error", ThemeColor::Named(Red)),
        ("warning", ThemeColor::Named(Yellow)),
        ("success", ThemeColor::Named(Green)),
        ("muted", ThemeColor::Named(DarkGray)),
        ("border", ThemeColor::Named(DarkGray)),
        ("status_fg", ThemeColor::Named(Reset)),
        ("status_bg", ThemeColor::Named(Reset)),
        ("tab_active_fg", ThemeColor::Named(Black)),
        ("tab_active_bg", ThemeColor::Named(Cyan)),
        ("on_accent", ThemeColor::Named(Black)),
    ])
}

fn light_palette() -> BTreeMap<&'static str, ThemeColor> {
    use Color::*;
    BTreeMap::from([
        ("accent", ThemeColor::Named(Blue)),
        ("directory", ThemeColor::Named(Blue)),
        ("mark", ThemeColor::Named(Magenta)),
        ("match", ThemeColor::Named(Red)),
        ("error", ThemeColor::Named(Red)),
        ("warning", ThemeColor::Named(Red)),
        ("success", ThemeColor::Named(Green)),
        ("muted", ThemeColor::Named(DarkGray)),
        ("border", ThemeColor::Named(DarkGray)),
        ("status_fg", ThemeColor::Named(Reset)),
        ("status_bg", ThemeColor::Named(Reset)),
        ("tab_active_fg", ThemeColor::Named(White)),
        ("tab_active_bg", ThemeColor::Named(Blue)),
        ("on_accent", ThemeColor::Named(White)),
    ])
}

fn high_contrast_palette() -> BTreeMap<&'static str, ThemeColor> {
    use Color::*;
    BTreeMap::from([
        ("accent", ThemeColor::Named(LightYellow)),
        ("directory", ThemeColor::Named(LightCyan)),
        ("mark", ThemeColor::Named(LightMagenta)),
        ("match", ThemeColor::Named(LightYellow)),
        ("error", ThemeColor::Named(LightRed)),
        ("warning", ThemeColor::Named(LightYellow)),
        ("success", ThemeColor::Named(LightGreen)),
        ("muted", ThemeColor::Named(White)),
        ("border", ThemeColor::Named(White)),
        ("status_fg", ThemeColor::Named(White)),
        ("status_bg", ThemeColor::Named(Black)),
        ("tab_active_fg", ThemeColor::Named(Black)),
        ("tab_active_bg", ThemeColor::Named(LightYellow)),
        ("on_accent", ThemeColor::Named(Black)),
    ])
}

fn solarized_palette() -> BTreeMap<&'static str, ThemeColor> {
    BTreeMap::from([
        ("accent", ThemeColor::Rgb(0x26, 0x8b, 0xd2)),
        ("directory", ThemeColor::Rgb(0x26, 0x8b, 0xd2)),
        ("mark", ThemeColor::Rgb(0xb5, 0x89, 0x00)),
        ("match", ThemeColor::Rgb(0xb5, 0x89, 0x00)),
        ("error", ThemeColor::Rgb(0xdc, 0x32, 0x2f)),
        ("warning", ThemeColor::Rgb(0xb5, 0x89, 0x00)),
        ("success", ThemeColor::Rgb(0x85, 0x99, 0x00)),
        ("muted", ThemeColor::Rgb(0x58, 0x6e, 0x75)),
        ("border", ThemeColor::Rgb(0x58, 0x6e, 0x75)),
        ("status_fg", ThemeColor::Rgb(0x93, 0xa1, 0xa1)),
        ("status_bg", ThemeColor::Rgb(0x00, 0x2b, 0x36)),
        ("tab_active_fg", ThemeColor::Rgb(0x00, 0x2b, 0x36)),
        ("tab_active_bg", ThemeColor::Rgb(0x26, 0x8b, 0xd2)),
        ("on_accent", ThemeColor::Rgb(0x00, 0x2b, 0x36)),
    ])
}

/// Parses `#rrggbb`, `#rgb`, or a common ANSI color name.
fn parse_theme_color(value: &str) -> Result<ThemeColor, String> {
    let trimmed = value.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        let rgb = match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1].repeat(2), 16);
                let g = u8::from_str_radix(&hex[1..2].repeat(2), 16);
                let b = u8::from_str_radix(&hex[2..3].repeat(2), 16);
                match (r, g, b) {
                    (Ok(r), Ok(g), Ok(b)) => Some((r, g, b)),
                    _ => None,
                }
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16);
                let g = u8::from_str_radix(&hex[2..4], 16);
                let b = u8::from_str_radix(&hex[4..6], 16);
                match (r, g, b) {
                    (Ok(r), Ok(g), Ok(b)) => Some((r, g, b)),
                    _ => None,
                }
            }
            _ => None,
        };
        return match rgb {
            Some((r, g, b)) => Ok(ThemeColor::Rgb(r, g, b)),
            None => Err(format!(
                "invalid color '{value}' (expected #rgb, #rrggbb, or an ANSI color name)"
            )),
        };
    }
    let color = match trimmed.to_ascii_lowercase().as_str() {
        "reset" | "default" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "dark_gray" | "darkgrey" | "dark_grey" => Color::DarkGray,
        "lightred" | "light_red" => Color::LightRed,
        "lightgreen" | "light_green" => Color::LightGreen,
        "lightyellow" | "light_yellow" => Color::LightYellow,
        "lightblue" | "light_blue" => Color::LightBlue,
        "lightmagenta" | "light_magenta" => Color::LightMagenta,
        "lightcyan" | "light_cyan" => Color::LightCyan,
        "white" => Color::White,
        other => {
            return Err(format!(
                "invalid color '{other}' (expected #rgb, #rrggbb, or an ANSI color name)"
            ));
        }
    };
    Ok(ThemeColor::Named(color))
}

const ANSI16: [(u8, u8, u8); 16] = [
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

fn nearest_16(r: u8, g: u8, b: u8) -> Color {
    let (mut best, mut best_dist) = (0usize, u32::MAX);
    for (index, &(pr, pg, pb)) in ANSI16.iter().enumerate() {
        let dist = color_distance(r, g, b, pr, pg, pb);
        if dist < best_dist {
            best = index;
            best_dist = dist;
        }
    }
    match best {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        8 => Color::DarkGray,
        9 => Color::LightRed,
        10 => Color::LightGreen,
        11 => Color::LightYellow,
        12 => Color::LightBlue,
        13 => Color::LightMagenta,
        14 => Color::LightCyan,
        _ => Color::White,
    }
}

fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    let mut best = 16u8;
    let mut best_dist = u32::MAX;
    for index in 16..=255u8 {
        let (pr, pg, pb) = xterm256_rgb(index);
        let dist = color_distance(r, g, b, pr, pg, pb);
        if dist < best_dist {
            best = index;
            best_dist = dist;
        }
    }
    best
}

fn xterm256_rgb(index: u8) -> (u8, u8, u8) {
    if index < 16 {
        return ANSI16[usize::from(index)];
    }
    if index < 232 {
        let cube = index - 16;
        let steps = [0u8, 95, 135, 175, 215, 255];
        let r = steps[usize::from(cube / 36)];
        let g = steps[usize::from((cube / 6) % 6)];
        let b = steps[usize::from(cube % 6)];
        (r, g, b)
    } else {
        let value = 8 + (index - 232) * 10;
        (value, value, value)
    }
}

fn color_distance(r: u8, g: u8, b: u8, pr: u8, pg: u8, pb: u8) -> u32 {
    let dr = i32::from(r) - i32::from(pr);
    let dg = i32::from(g) - i32::from(pg);
    let db = i32::from(b) - i32::from(pb);
    (dr * dr + dg * dg + db * db).cast_unsigned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_palettes_resolve_with_depth_fallbacks() {
        let overrides = BTreeMap::from([("accent".to_string(), "#268bd2".to_string())]);
        let truecolor = built_in("default", ColorDepth::TrueColor, &overrides).unwrap();
        assert_eq!(truecolor.accent, Color::Rgb(0x26, 0x8b, 0xd2));

        let indexed = built_in("default", ColorDepth::Indexed256, &overrides).unwrap();
        assert!(matches!(indexed.accent, Color::Indexed(_)));

        let ansi = built_in("default", ColorDepth::Ansi16, &overrides).unwrap();
        assert!(matches!(
            ansi.accent,
            Color::Blue | Color::LightBlue | Color::Cyan | Color::LightCyan
        ));

        assert_eq!(truecolor.directory, Color::Blue);
        assert_eq!(indexed.directory, Color::Blue);
    }

    #[test]
    fn invalid_themes_and_colors_are_rejected() {
        assert!(built_in("missing", ColorDepth::Ansi16, &BTreeMap::new()).is_err());
        let overrides = BTreeMap::from([("accent".to_string(), "not-a-color".to_string())]);
        assert!(built_in("default", ColorDepth::Ansi16, &overrides).is_err());
        let overrides = BTreeMap::from([("nope".to_string(), "#ffffff".to_string())]);
        assert!(built_in("default", ColorDepth::Ansi16, &overrides).is_err());
    }

    #[test]
    fn parses_hex_and_ansi_colors() {
        assert_eq!(
            parse_theme_color("#0f8").unwrap(),
            ThemeColor::Rgb(0x00, 0xff, 0x88)
        );
        assert_eq!(
            parse_theme_color("#102030").unwrap(),
            ThemeColor::Rgb(0x10, 0x20, 0x30)
        );
        assert_eq!(
            parse_theme_color("LightBlue").unwrap(),
            ThemeColor::Named(Color::LightBlue)
        );
        assert!(parse_theme_color("#12").is_err());
    }

    #[test]
    fn detects_color_depth_from_environment_values() {
        assert_eq!(
            ColorDepth::from_env(Some("truecolor"), Some("xterm-256color")),
            ColorDepth::TrueColor
        );
        assert_eq!(
            ColorDepth::from_env(None, Some("screen-256color")),
            ColorDepth::Indexed256
        );
        assert_eq!(
            ColorDepth::from_env(None, Some("vt100")),
            ColorDepth::Ansi16
        );
        assert_eq!(ColorDepth::parse("auto").unwrap(), ColorDepth::detect());
        assert!(ColorDepth::parse("bogus").is_err());
    }
}
