//! Colours and fonts, derived from the terminal's own colours and overridden by
//! `$XDG_CONFIG_HOME/rex-markdown/config` (or `$REX_MARKDOWN_CONFIG`):
//!
//! ```text
//! # key = value; colours are #rgb, #rrggbb or #rrggbbaa
//! background = transparent   # or: terminal, #1e1e2e
//! foreground = #cdd6f4
//! link = #89b4fa
//! scale = 1.1
//! density = 1.15             # >1 tighter, <1 looser
//! ```

use std::path::PathBuf;

use crate::canvas::{Rgb, Rgba, luma, mix};

#[derive(Clone, Copy)]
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
    /// Above 1 tightens line spacing and gaps; below 1 loosens them.
    pub density: f32,
}

pub struct Config {
    pub font: Option<String>,
    pub mono_font: Option<String>,
    pub scale: f32,
    pub density: f32,
    values: Vec<(String, String)>,
}

const DEFAULT_FG: Rgb = [0xd8, 0xdc, 0xe2];
const DEFAULT_BG: Rgb = [0x1c, 0x1e, 0x24];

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
    Some([
        digits[0],
        digits[1],
        digits[2],
        *digits.get(3).unwrap_or(&255),
    ])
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
    pub fn load() -> Self {
        let text = config_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Self {
        let values: Vec<(String, String)> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| {
                let v = v.trim();
                let v = v.split(" #").next().unwrap_or(v);
                (k.trim().replace('-', "_"), v.trim().to_string())
            })
            .collect();
        let get = |k: &str| {
            values
                .iter()
                .rev()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
        };
        Config {
            font: get("font").filter(|s| !s.is_empty()),
            mono_font: get("mono_font").filter(|s| !s.is_empty()),
            scale: get("scale").and_then(|s| s.parse().ok()).unwrap_or(1.0),
            density: get("density")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|d| d.is_finite())
                .map_or(1.0, |d| d.clamp(0.5, 2.0)),
            values,
        }
    }

    fn color(&self, key: &str) -> Option<Rgba> {
        let v = self.values.iter().rev().find(|(k, _)| k == key)?;
        parse_color(&v.1)
    }

    fn rgb(&self, key: &str) -> Option<Rgb> {
        self.color(key).map(|c| [c[0], c[1], c[2]])
    }

    /// Builds the theme from the terminal's reported colours plus overrides.
    pub fn theme(&self, term_fg: Option<Rgb>, term_bg: Option<Rgb>) -> Theme {
        let background = self
            .values
            .iter()
            .rev()
            .find(|(k, _)| k == "background")
            .map(|(_, v)| v.as_str())
            .unwrap_or("transparent");
        let explicit_bg = parse_color(background).map(|c| [c[0], c[1], c[2]]);
        let page = explicit_bg.or(term_bg).unwrap_or(DEFAULT_BG);
        let bg = match background {
            "transparent" | "none" => None,
            _ => Some(page),
        };
        let fg = self.rgb("foreground").or(term_fg).unwrap_or(DEFAULT_FG);
        let dark = luma(page) < 0.5;
        Theme {
            bg,
            page,
            fg,
            heading: self.rgb("heading").unwrap_or(fg),
            muted: self.rgb("muted").unwrap_or_else(|| mix(fg, page, 0.4)),
            link: self.rgb("link").unwrap_or(if dark {
                [0x6c, 0xb6, 0xff]
            } else {
                [0x09, 0x69, 0xda]
            }),
            code_fg: self.rgb("code").unwrap_or(if dark {
                [0xff, 0x9e, 0x80]
            } else {
                [0xb3, 0x2a, 0x4a]
            }),
            // Fills are the text colour at low opacity, so they suit any background.
            code_bg: self
                .color("code_background")
                .unwrap_or(with_alpha(fg, if dark { 0.08 } else { 0.05 })),
            rule: self.color("rule").unwrap_or(with_alpha(fg, 0.2)),
            quote_bar: self.color("quote").unwrap_or(with_alpha(fg, 0.3)),
            density: self.density,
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
    fn transparent_by_default() {
        let t = Config::parse("").theme(Some([200, 200, 200]), Some([10, 10, 10]));
        assert!(t.bg.is_none());
        assert_eq!(t.page, [10, 10, 10]);
        assert_eq!(t.fg, [200, 200, 200]);
    }

    #[test]
    fn overrides() {
        let c = Config::parse(
            "# comment\nbackground = #ffffff\nlink=#ff0000 # red\nscale = 1.5\nmono-font = Iosevka\n",
        );
        let t = c.theme(None, None);
        assert_eq!(t.bg, Some([255, 255, 255]));
        assert_eq!(t.link, [255, 0, 0]);
        assert_eq!(c.scale, 1.5);
        assert_eq!(c.density, 1.0);
        assert_eq!(Config::parse("density = 9").theme(None, None).density, 2.0);
        assert_eq!(
            Config::parse("density = 1.2").theme(None, None).density,
            1.2
        );
        assert_eq!(c.mono_font.as_deref(), Some("Iosevka"));
        let t = Config::parse("background = terminal").theme(None, Some([1, 2, 3]));
        assert_eq!(t.bg, Some([1, 2, 3]));
    }
}
