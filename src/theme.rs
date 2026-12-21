//! Colours and fonts: a named palette (Catppuccin Macchiato by default, or
//! `terminal` to derive everything from the terminal's own colours) with
//! per-key overrides from `$XDG_CONFIG_HOME/rex-markdown/config` (or
//! `$REX_MARKDOWN_CONFIG`):
//!
//! ```text
//! # key = value; colours are #rgb, #rrggbb or #rrggbbaa
//! theme = catppuccin-mocha    # or: terminal, catppuccin-latte, ...
//! background = transparent    # or: theme, terminal, #1e1e2e
//! link = #89b4fa
//! scale = 1.1
//! density = 1.15              # >1 tighter, <1 looser
//! width = fixed               # or: full (the default), or a number of characters
//! ```

use std::path::PathBuf;

use crate::canvas::{Rgb, Rgba, luma, mix};

/// Colours for highlighted code.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Syntax {
    pub keyword: Rgb,
    pub string: Rgb,
    pub comment: Rgb,
    pub function: Rgb,
    pub kind: Rgb,
    pub number: Rgb,
    pub property: Rgb,
    pub operator: Rgb,
    pub punctuation: Rgb,
    pub builtin: Rgb,
    pub escape: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Alerts {
    pub note: Rgb,
    pub tip: Rgb,
    pub important: Rgb,
    pub warning: Rgb,
    pub caution: Rgb,
}

impl From<[Rgb; 5]> for Alerts {
    fn from([note, tip, important, warning, caution]: [Rgb; 5]) -> Self {
        Alerts {
            note,
            tip,
            important,
            warning,
            caution,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    /// None draws nothing behind the text, so the terminal shows through.
    pub bg: Option<Rgb>,
    /// The colour the page sits on, for colours that must contrast with it.
    pub page: Rgb,
    pub fg: Rgb,
    pub heading: Rgb,
    pub muted: Rgb,
    pub link: Rgb,
    pub code_fg: Rgb,
    pub code_bg: Rgba,
    pub rule: Rgba,
    pub quote_bar: Rgba,
    /// Note, tip, important, warning, caution. Caution also marks removals.
    pub alerts: Alerts,
    pub syntax: Syntax,
    /// Above 1 tightens line spacing and gaps; below 1 loosens them.
    pub density: f32,
    pub measure: Measure,
    /// Weight of H1–H3 (100–900); H4–H6 are never lighter than semibold.
    pub heading_weight: u16,
}

struct Palette {
    name: &'static str,
    base: Rgb,
    text: Rgb,
    muted: Rgb,
    link: Rgb,
    code: Rgb,
    alerts: [Rgb; 5],
    /// Sky, lavender, pink: the rest of the syntax colours.
    extra: [Rgb; 3],
    /// Type the theme is designed with, used unless the config sets it.
    typography: Option<Typography>,
    /// Drawn on its own page by default: its look depends on it, and not
    /// every terminal reports its background to detect a clash with.
    opaque: bool,
    /// Body text is the terminal's foreground, as in Claude Code.
    terminal_text: bool,
    /// Inline code's colour, else the body text's.
    inline_code: Option<Rgb>,
}

struct Typography {
    heading_font: &'static str,
    heading_weight: u16,
    density: f32,
}

/// The Claude themes' type: serif headings at regular weight, open leading.
const CLAUDE_TYPE: Typography = Typography {
    heading_font: "Literata",
    heading_weight: 400,
    density: 0.8,
};

const fn hex(v: u32) -> Rgb {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

const MACCHIATO: Palette = Palette {
    name: "catppuccin-macchiato",
    typography: None,
    opaque: false,
    terminal_text: false,
    inline_code: None,
    extra: [hex(0x91d7e3), hex(0xb7bdf8), hex(0xf5bde6)],
    base: hex(0x24273a),
    text: hex(0xcad3f5),
    muted: hex(0x939ab7),
    link: hex(0x8aadf4),
    code: hex(0xf5a97f),
    alerts: [
        hex(0x8aadf4),
        hex(0xa6da95),
        hex(0xc6a0f6),
        hex(0xeed49f),
        hex(0xed8796),
    ],
};

/// Catppuccin flavours: base, text, overlay2, blue, peach; alerts are blue,
/// green, mauve, yellow, red.
const PALETTES: [Palette; 6] = [
    Palette {
        name: "catppuccin-latte",
        typography: None,
        opaque: false,
        terminal_text: false,
        inline_code: None,
        extra: [hex(0x04a5e5), hex(0x7287fd), hex(0xea76cb)],
        base: hex(0xeff1f5),
        text: hex(0x4c4f69),
        muted: hex(0x7c7f93),
        link: hex(0x1e66f5),
        code: hex(0xfe640b),
        alerts: [
            hex(0x1e66f5),
            hex(0x40a02b),
            hex(0x8839ef),
            hex(0xdf8e1d),
            hex(0xd20f39),
        ],
    },
    Palette {
        name: "catppuccin-frappe",
        typography: None,
        opaque: false,
        terminal_text: false,
        inline_code: None,
        extra: [hex(0x99d1db), hex(0xbabbf1), hex(0xf4b8e4)],
        base: hex(0x303446),
        text: hex(0xc6d0f5),
        muted: hex(0x949cbb),
        link: hex(0x8caaee),
        code: hex(0xef9f76),
        alerts: [
            hex(0x8caaee),
            hex(0xa6d189),
            hex(0xca9ee6),
            hex(0xe5c890),
            hex(0xe78284),
        ],
    },
    MACCHIATO,
    Palette {
        name: "catppuccin-mocha",
        typography: None,
        opaque: false,
        terminal_text: false,
        inline_code: None,
        extra: [hex(0x89dceb), hex(0xb4befe), hex(0xf5c2e7)],
        base: hex(0x1e1e2e),
        text: hex(0xcdd6f4),
        muted: hex(0x9399b2),
        link: hex(0x89b4fa),
        code: hex(0xfab387),
        alerts: [
            hex(0x89b4fa),
            hex(0xa6e3a1),
            hex(0xcba6f7),
            hex(0xf9e2af),
            hex(0xf38ba8),
        ],
    },
    // Anthropic's ivory and ink, with Latte's accents.
    Palette {
        name: "claude-light",
        typography: Some(CLAUDE_TYPE),
        opaque: true,
        terminal_text: false,
        inline_code: None,
        extra: [hex(0x04a5e5), hex(0x7287fd), hex(0xea76cb)],
        base: hex(0xfaf9f5),
        text: hex(0x141413),
        muted: hex(0x73726c),
        link: hex(0x1e66f5),
        code: hex(0xfe640b),
        alerts: [
            hex(0x1e66f5),
            hex(0x40a02b),
            hex(0x8839ef),
            hex(0xdf8e1d),
            hex(0xd20f39),
        ],
    },
    // Claude Code's dark theme, as it draws (rex capture): the terminal's
    // foreground (white when unknown), secondary text, suggestion blue (also
    // inline code), Claude orange; success, auto-accept, warning and error;
    // plan-mode teal, permission blue, bash pink. Like Claude Code it draws on
    // the terminal's background.
    Palette {
        name: "claude-dark",
        typography: Some(CLAUDE_TYPE),
        opaque: false,
        terminal_text: true,
        inline_code: Some(hex(0xb1b9f9)),
        extra: [hex(0x48968c), hex(0x93a5ff), hex(0xfd5db1)],
        base: hex(0x262626),
        text: hex(0xffffff),
        muted: hex(0xa8a8a8),
        link: hex(0xb1b9f9),
        code: hex(0xd77757),
        alerts: [
            hex(0xb1b9f9),
            hex(0x4eba65),
            hex(0xaf87ff),
            hex(0xffc107),
            hex(0xff6b80),
        ],
    },
];

#[derive(Clone, Copy)]
enum Scheme {
    Terminal,
    Named(&'static Palette),
}

impl Scheme {
    fn parse(name: &str) -> Option<Self> {
        let name = name
            .to_ascii_lowercase()
            .replace(['_', ' '], "-")
            .replace('é', "e");
        if name == "terminal" {
            return Some(Scheme::Terminal);
        }
        PALETTES
            .iter()
            .find(|p| p.name == name || p.name.strip_prefix("catppuccin-") == Some(&name))
            .map(Scheme::Named)
    }

    fn palette(self) -> Option<&'static Palette> {
        match self {
            Scheme::Terminal => None,
            Scheme::Named(palette) => Some(palette),
        }
    }
}

impl Default for Scheme {
    fn default() -> Self {
        Scheme::Named(&MACCHIATO)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Background {
    Transparent,
    Theme,
    Terminal,
    Color(Rgb),
}

impl Background {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "transparent" | "none" => Some(Background::Transparent),
            "theme" => Some(Background::Theme),
            "terminal" => Some(Background::Terminal),
            _ => rgb(s).map(Background::Color),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Measure {
    Full,
    Chars(f32),
}

impl Measure {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "full" => Some(Measure::Full),
            "fixed" => Some(Measure::Chars(DEFAULT_CHARS)),
            _ => within(s, 30.0, 200.0).map(Measure::Chars),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom(f32);

impl Zoom {
    pub const ONE: Zoom = Zoom(1.0);
    const MIN: f32 = 0.4;
    const MAX: f32 = 4.0;

    fn parse(s: &str) -> Option<Self> {
        within(s, Self::MIN, Self::MAX).map(Zoom)
    }

    pub fn factor(self) -> f32 {
        self.0
    }

    pub fn larger(self) -> Self {
        Zoom((self.0 * 1.1).min(Self::MAX))
    }

    pub fn smaller(self) -> Self {
        Zoom((self.0 / 1.1).max(Self::MIN))
    }
}

#[derive(Default)]
struct Overrides {
    foreground: Option<Rgb>,
    heading: Option<Rgb>,
    muted: Option<Rgb>,
    link: Option<Rgb>,
    code: Option<Rgb>,
    code_background: Option<Rgba>,
    rule: Option<Rgba>,
    quote: Option<Rgba>,
}

pub struct Config {
    pub font: Option<String>,
    pub mono_font: Option<String>,
    pub heading_font: Option<String>,
    pub heading_weight: u16,
    pub scale: Zoom,
    pub density: f32,
    /// Edited text types itself in after a reload (`animate = false` turns it off).
    pub animate: bool,
    pub ignored: Vec<String>,
    measure: Measure,
    fixed_chars: f32,
    scheme: Scheme,
    background: Option<Background>,
    colors: Overrides,
}

/// Body measure, in average characters per line.
const DEFAULT_CHARS: f32 = 68.0;
const DEFAULT_FG: Rgb = [0xd8, 0xdc, 0xe2];
const DEFAULT_BG: Rgb = [0x1c, 0x1e, 0x24];
/// GitHub's alert colours, for the terminal theme.
const TERMINAL_ALERTS: [Rgb; 5] = [
    [0x4a, 0x8f, 0xe7],
    [0x3f, 0xb9, 0x50],
    [0xab, 0x7d, 0xf8],
    [0xd2, 0x99, 0x22],
    [0xf8, 0x51, 0x49],
];

fn with_alpha(c: Rgb, a: f32) -> Rgba {
    [c[0], c[1], c[2], (a * 255.0).round() as u8]
}

pub fn parse_color(s: &str) -> Option<Rgba> {
    let h = s.strip_prefix('#')?;
    let digits: Vec<u8> = match h.len() {
        3 | 4 => h
            .chars()
            .map(|c| c.to_digit(16).map(|d| d as u8 * 17))
            .collect::<Option<_>>()?,
        6 | 8 => (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok())
            .collect::<Option<_>>()?,
        _ => return None,
    };
    let [r, g, b, ref alpha @ ..] = digits[..] else {
        return None;
    };
    Some([r, g, b, alpha.first().copied().unwrap_or(255)])
}

fn rgb(s: &str) -> Option<Rgb> {
    parse_color(s).map(|[r, g, b, _]| [r, g, b])
}

fn within(s: &str, min: f32, max: f32) -> Option<f32> {
    let n: f32 = s.parse().ok()?;
    (n.is_finite() && n > 0.0).then(|| n.clamp(min, max))
}

fn switch(s: &str) -> Option<bool> {
    match s {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn set<T>(slot: &mut Option<T>, value: Option<T>) -> bool {
    let valid = value.is_some();
    if valid {
        *slot = value;
    }
    valid
}

/// A font weight: a CSS name or a number from 100 to 900.
fn weight(s: &str) -> Option<u16> {
    Some(
        match s.to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
            "thin" => 100,
            "extralight" => 200,
            "light" => 300,
            "regular" | "normal" => 400,
            "medium" => 500,
            "semibold" => 600,
            "bold" => 700,
            "extrabold" => 800,
            "black" => 900,
            n => n.parse().ok().filter(|w| (100..=900).contains(w))?,
        },
    )
}

fn config_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("REX_MARKDOWN_CONFIG") {
        return Some(PathBuf::from(p));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("rex-markdown").join("config"))
}

impl Default for Config {
    fn default() -> Self {
        Self::parse("")
    }
}

impl Config {
    pub fn fonts(&self) -> crate::layout::Fonts {
        crate::layout::Fonts::load(
            self.font.as_deref(),
            self.mono_font.as_deref(),
            self.heading_font.as_deref(),
        )
    }

    pub fn load() -> Self {
        let text = config_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Self {
        let (mut font, mut mono_font, mut heading_font) = (None, None, None);
        let (mut heading_weight, mut scale, mut density) = (None, None, None);
        let (mut animate, mut measure, mut scheme) = (None, None, None);
        let mut background = None;
        let mut colors = Overrides::default();
        let mut ignored = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=').unwrap_or((line, ""));
            let value = value.trim();
            let value = value.split(" #").next().unwrap_or(value).trim();
            let family = || Some(value.to_string());
            let valid = match key.trim().replace('-', "_").as_str() {
                "theme" => set(&mut scheme, Scheme::parse(value)),
                "background" => set(&mut background, Background::parse(value)),
                "foreground" => set(&mut colors.foreground, rgb(value)),
                "heading" => set(&mut colors.heading, rgb(value)),
                "muted" => set(&mut colors.muted, rgb(value)),
                "link" => set(&mut colors.link, rgb(value)),
                "code" => set(&mut colors.code, rgb(value)),
                "code_background" => set(&mut colors.code_background, parse_color(value)),
                "rule" => set(&mut colors.rule, parse_color(value)),
                "quote" => set(&mut colors.quote, parse_color(value)),
                "font" => set(&mut font, family()),
                "mono_font" => set(&mut mono_font, family()),
                "heading_font" => set(&mut heading_font, family()),
                "heading_weight" => set(&mut heading_weight, weight(value)),
                "scale" => set(&mut scale, Zoom::parse(value)),
                "density" => set(&mut density, within(value, 0.5, 2.0)),
                "width" => set(&mut measure, Measure::parse(value)),
                "animate" => set(&mut animate, switch(value)),
                _ => false,
            };
            if !valid {
                ignored.push(format!("config line {} ignored: {line}", i + 1));
            }
        }
        let scheme = scheme.unwrap_or_default();
        let typo = scheme.palette().and_then(|p| p.typography.as_ref());
        let named = |family: &String| !family.is_empty();
        let measure = measure.unwrap_or(Measure::Full);
        Config {
            font: font.filter(named),
            mono_font: mono_font.filter(named),
            heading_font: heading_font
                .or(typo.map(|t| t.heading_font.to_string()))
                .filter(named),
            heading_weight: heading_weight
                .or(typo.map(|t| t.heading_weight))
                .unwrap_or(600),
            scale: scale.unwrap_or(Zoom::ONE),
            density: density.or(typo.map(|t| t.density)).unwrap_or(1.0),
            animate: animate.unwrap_or(true),
            ignored,
            measure,
            fixed_chars: match measure {
                Measure::Full => DEFAULT_CHARS,
                Measure::Chars(n) => n,
            },
            scheme,
            background,
            colors,
        }
    }

    pub fn toggle_width(&mut self) -> Measure {
        self.measure = match self.measure {
            Measure::Full => Measure::Chars(self.fixed_chars),
            Measure::Chars(_) => Measure::Full,
        };
        self.measure
    }

    /// Builds the theme from the named palette (or, for `terminal`, the
    /// terminal's reported colours) plus overrides.
    pub fn theme(&self, term_fg: Option<Rgb>, term_bg: Option<Rgb>) -> Theme {
        let pal = self.scheme.palette();
        let background = self.background.unwrap_or(match pal {
            Some(p) if p.opaque => Background::Theme,
            _ => Background::Transparent,
        });
        let base = pal.map(|p| p.base);
        let page = match background {
            Background::Color(c) => c,
            Background::Terminal => term_bg.or(base).unwrap_or(DEFAULT_BG),
            Background::Theme | Background::Transparent => base.or(term_bg).unwrap_or(DEFAULT_BG),
        };
        // A light theme over a dark terminal (or the reverse) would be
        // unreadable without its own background.
        let clashes =
            matches!((base, term_bg), (Some(b), Some(t)) if (luma(b) < 0.5) != (luma(t) < 0.5));
        let bg = match background {
            Background::Transparent if !clashes => None,
            _ => Some(page),
        };
        // Terminals that report only their background (Rex): a palette's
        // base implies its text colour.
        let term_fg = term_fg.or_else(|| {
            let bg = term_bg?;
            PALETTES.iter().find(|p| p.base == bg).map(|p| p.text)
        });
        let fg = self
            .colors
            .foreground
            .or(match pal {
                Some(p) if p.terminal_text => term_fg.or(Some(p.text)),
                Some(p) => Some(p.text),
                None => term_fg,
            })
            .unwrap_or(DEFAULT_FG);
        let dark = luma(page) < 0.5;
        let alerts = pal.map_or(TERMINAL_ALERTS, |p| p.alerts);
        Theme {
            bg,
            page,
            fg,
            heading: self.colors.heading.unwrap_or(fg),
            muted: self
                .colors
                .muted
                .or(pal.map(|p| p.muted))
                .unwrap_or_else(|| mix(fg, page, 0.4)),
            link: self.colors.link.or(pal.map(|p| p.link)).unwrap_or(if dark {
                [0x6c, 0xb6, 0xff]
            } else {
                [0x09, 0x69, 0xda]
            }),
            // Inline code reads as text on a chip; `code` gives it its own colour.
            code_fg: self
                .colors
                .code
                .or(pal.and_then(|p| p.inline_code))
                .unwrap_or(fg),
            alerts: alerts.into(),
            syntax: match pal {
                Some(p) => {
                    let [blue, green, mauve, yellow, red] = p.alerts;
                    let [sky, lavender, pink] = p.extra;
                    Syntax {
                        keyword: mauve,
                        string: green,
                        comment: p.muted,
                        function: blue,
                        kind: yellow,
                        number: p.code,
                        property: lavender,
                        operator: sky,
                        punctuation: p.muted,
                        builtin: red,
                        escape: pink,
                    }
                }
                None => {
                    let [blue, green, mauve, yellow, red] = TERMINAL_ALERTS;
                    let muted = mix(fg, page, 0.4);
                    Syntax {
                        keyword: red,
                        string: green,
                        comment: muted,
                        function: mauve,
                        kind: yellow,
                        number: blue,
                        property: blue,
                        operator: fg,
                        punctuation: muted,
                        builtin: red,
                        escape: mauve,
                    }
                }
            },
            // Fills are the text colour at low opacity, so they suit any background.
            code_bg: self
                .colors
                .code_background
                .unwrap_or(with_alpha(fg, if dark { 0.08 } else { 0.05 })),
            rule: self.colors.rule.unwrap_or(with_alpha(fg, 0.2)),
            quote_bar: self.colors.quote.unwrap_or(with_alpha(fg, 0.3)),
            density: self.density,
            measure: self.measure,
            heading_weight: self.heading_weight,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("#10203040"), Some([16, 32, 48, 64]));
        assert_eq!(parse_color("red"), None);
    }

    #[test]
    fn macchiato_transparent_by_default() {
        let t = Config::parse("").theme(Some([200, 200, 200]), Some([10, 10, 10]));
        assert!(t.bg.is_none());
        assert_eq!(t.page, hex(0x24273a));
        assert_eq!(t.fg, hex(0xcad3f5));
        assert_eq!(t.alerts.caution, hex(0xed8796));
    }

    #[test]
    fn claude_themes() {
        let c = Config::parse("theme = claude-light");
        assert_eq!(c.heading_font.as_deref(), Some("Literata"));
        assert_eq!((c.heading_weight, c.density), (400, 0.8));
        let t = c.theme(None, None);
        assert_eq!((t.fg, t.page), ([0x14, 0x14, 0x13], [0xfa, 0xf9, 0xf5]));
        assert_eq!(t.bg, Some([0xfa, 0xf9, 0xf5]));
        let t = Config::parse("theme = claude-dark\nbackground = transparent").theme(None, None);
        assert_eq!(t.bg, None);
        let c = Config::parse("theme = claude-dark\nheading_font = Inter\ndensity = 1");
        assert_eq!((c.heading_font.as_deref(), c.density), (Some("Inter"), 1.0));
        assert_eq!(Config::parse("").heading_font, None);
    }

    #[test]
    fn claude_dark_follows_the_terminal() {
        let c = Config::parse("theme = claude-dark");
        let t = c.theme(None, None);
        assert_eq!((t.fg, t.code_fg), ([255; 3], [0xb1, 0xb9, 0xf9]));
        // Rex reports only its background; Macchiato's base implies its text.
        let t = c.theme(None, Some([0x24, 0x27, 0x3a]));
        assert_eq!(t.fg, [0xca, 0xd3, 0xf5]);
        assert_eq!(t.bg, None);
        let t = c.theme(Some([1, 2, 3]), None);
        assert_eq!(t.fg, [1, 2, 3]);
        assert_eq!(
            Config::parse("theme = mocha")
                .theme(Some([1, 2, 3]), None)
                .fg[0],
            0xcd
        );
    }

    #[test]
    fn heading_weight() {
        assert_eq!(Config::parse("").heading_weight, 600);
        assert_eq!(
            Config::parse("heading_weight = Regular").heading_weight,
            400
        );
        assert_eq!(Config::parse("heading_weight = 300").heading_weight, 300);
        assert_eq!(Config::parse("heading_weight = heavy").heading_weight, 600);
    }

    #[test]
    fn named_themes() {
        let term =
            Config::parse("theme = terminal").theme(Some([200, 200, 200]), Some([10, 10, 10]));
        assert_eq!((term.page, term.fg), ([10, 10, 10], [200, 200, 200]));
        let latte = Config::parse("theme = Latte").theme(None, None);
        assert_eq!(latte.fg, hex(0x4c4f69));
        let frappe = Config::parse("theme = catppuccin-frappé").theme(None, None);
        assert_eq!(frappe.page, hex(0x303446));
        let unknown = Config::parse("theme = nope").theme(None, None);
        assert_eq!(unknown.fg, hex(0xcad3f5));
        let t = Config::parse("theme = mocha\nlink = #ff0000").theme(None, None);
        assert_eq!((t.fg, t.link), (hex(0xcdd6f4), [255, 0, 0]));
        let t = Config::parse("background = terminal").theme(None, Some([1, 2, 3]));
        assert_eq!(t.bg, Some([1, 2, 3]));
    }

    #[test]
    fn fills_when_theme_and_terminal_clash() {
        let dark_term = Some([0x1e, 0x1e, 0x2e]);
        let latte = Config::parse("theme = latte").theme(None, dark_term);
        assert_eq!(latte.bg, Some(hex(0xeff1f5)));
        let mocha = Config::parse("theme = mocha").theme(None, dark_term);
        assert_eq!(mocha.bg, None);
        let unknown_term = Config::parse("theme = latte").theme(None, None);
        assert_eq!(unknown_term.bg, None);
        let terminal = Config::parse("theme = terminal").theme(None, Some([250, 250, 250]));
        assert_eq!(terminal.bg, None);
        let forced = Config::parse("theme = mocha\nbackground = theme").theme(None, dark_term);
        assert_eq!(forced.bg, Some(hex(0x1e1e2e)));
    }

    #[test]
    fn overrides() {
        let c = Config::parse(
            "# comment\nbackground = #ffffff\nlink=#ff0000 # red\nscale = 1.5\nmono-font = Iosevka\n",
        );
        let t = c.theme(None, None);
        assert_eq!(t.bg, Some([255, 255, 255]));
        assert_eq!(t.link, [255, 0, 0]);
        assert_eq!(c.scale.factor(), 1.5);
        assert_eq!(c.density, 1.0);
        assert_eq!(Config::parse("density = 9").theme(None, None).density, 2.0);
        assert_eq!(
            Config::parse("density = 1.2").theme(None, None).density,
            1.2
        );
        assert_eq!(c.mono_font.as_deref(), Some("Iosevka"));
        let measure = |s: &str| Config::parse(s).theme(None, None).measure;
        assert_eq!(measure(""), Measure::Full);
        assert_eq!(measure("width = full"), Measure::Full);
        assert_eq!(measure("width = fixed"), Measure::Chars(68.0));
        assert_eq!(measure("width = 90"), Measure::Chars(90.0));
        assert_eq!(measure("width = 5"), Measure::Chars(30.0));
        let t = Config::parse("background = terminal").theme(None, Some([1, 2, 3]));
        assert_eq!(t.bg, Some([1, 2, 3]));
    }

    #[test]
    fn the_width_toggles_between_full_and_the_configured_column() {
        let mut c = Config::parse("width = 90");
        assert_eq!(c.toggle_width(), Measure::Full);
        assert_eq!(c.toggle_width(), Measure::Chars(90.0));
        let mut c = Config::parse("");
        assert_eq!(c.toggle_width(), Measure::Chars(68.0));
    }

    #[test]
    fn lines_that_mean_nothing_are_reported_and_leave_the_defaults() {
        let bad = "theme = nope\n\n# fine\nlink = #zzz\nscale = nan\nscale = -1\n\
                   width = wide\ndensity = inf\nanimate = maybe\nlinks = #fff\ntheme";
        let c = Config::parse(bad);
        assert_eq!(c.ignored.len(), 9);
        assert_eq!(c.ignored[0], "config line 1 ignored: theme = nope");
        assert_eq!(c.ignored[1], "config line 4 ignored: link = #zzz");
        assert!(c.theme(None, None) == Config::parse("").theme(None, None));
        assert_eq!((c.scale, c.animate), (Zoom::ONE, true));
        assert_eq!(Config::parse("scale = 1e9").scale.factor(), 4.0);
    }

    #[test]
    fn every_documented_key_is_understood() {
        let sample = "theme = catppuccin-macchiato # also: catppuccin-latte\n\
                      background = transparent    # or: theme\n\
                      foreground = #cad3f5\nheading = #cad3f5\nmuted = #939ab7\n\
                      link = #8aadf4\ncode = #f5a97f\ncode_background = #cad3f514 # alpha\n\
                      rule = #cad3f533\nquote = #cad3f54d\nfont = Inter\n\
                      heading_font = Literata\nheading_weight = semibold\n\
                      mono_font = JetBrains Mono\nscale = 1.0\ndensity = 1.0\n\
                      width = full\nanimate = true\n";
        assert_eq!(Config::parse(sample).ignored, [""; 0]);
    }
}
