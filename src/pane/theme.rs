//! The pane's colours: style.css here, overridden by the user's
//! `~/.config/agent-desk/style.css`. Only its `--name: value` variables count.

use crate::util::config_dir;

use std::cell::Cell;
use std::fs;

use eframe::egui::{Color32, CornerRadius};

const DEFAULT: &str = include_str!("style.css");

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Theme {
    pub crust: Color32,
    pub mantle: Color32,
    pub base: Color32,
    pub surface0: Color32,
    pub surface1: Color32,
    pub overlay0: Color32,
    pub overlay1: Color32,
    pub subtext0: Color32,
    pub text: Color32,
    pub mauve: Color32,
    pub blue: Color32,
    pub green: Color32,
    pub peach: Color32,
    pub red: Color32,
    pub radius: CornerRadius,
}

thread_local! {
    // The UI runs on one thread, the only one that draws.
    static CURRENT: Cell<Theme> = Cell::new(Theme::default().with(DEFAULT).0);
}

pub fn theme() -> Theme {
    CURRENT.get()
}

/// The user's style.css, None without one.
pub fn read_user() -> Option<String> {
    fs::read_to_string(config_dir().join("style.css")).ok()
}

/// Make `css` over the defaults the current theme; what it got wrong goes to stderr.
pub fn apply(css: Option<&str>) {
    let (theme, problems) = Theme::default().with(DEFAULT).0.with(css.unwrap_or(""));
    for p in problems {
        eprintln!("agent-desk pane: style.css: {p}");
    }
    CURRENT.set(theme);
}

impl Theme {
    /// This theme with the variables `css` sets, and a line for each one it couldn't use.
    fn with(mut self, css: &str) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let css = without_comments(css);
        for declaration in css.split(['{', '}', ';']) {
            let Some((name, value)) = declaration.trim().strip_prefix("--").and_then(|d| d.split_once(':')) else { continue };
            let (name, value) = (name.trim(), value.trim());
            let ok = if name == "radius" {
                value.strip_suffix("px").unwrap_or(value).trim_end().parse().map(|r| self.radius = CornerRadius::same(r)).is_ok()
            } else if let Some(slot) = self.color_mut(name) {
                hex(value).map(|c| *slot = c).is_some()
            } else {
                problems.push(format!("unknown variable --{name}"));
                continue;
            };
            if !ok {
                problems.push(format!("can't read --{name}: {value}"));
            }
        }
        (self, problems)
    }

    fn color_mut(&mut self, name: &str) -> Option<&mut Color32> {
        Some(match name {
            "crust" => &mut self.crust,
            "mantle" => &mut self.mantle,
            "base" => &mut self.base,
            "surface0" => &mut self.surface0,
            "surface1" => &mut self.surface1,
            "overlay0" => &mut self.overlay0,
            "overlay1" => &mut self.overlay1,
            "subtext0" => &mut self.subtext0,
            "text" => &mut self.text,
            "mauve" => &mut self.mauve,
            "blue" => &mut self.blue,
            "green" => &mut self.green,
            "peach" => &mut self.peach,
            "red" => &mut self.red,
            _ => return None,
        })
    }
}

fn without_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some((before, comment)) = rest.split_once("/*") {
        out.push_str(before);
        rest = comment.split_once("*/").map_or("", |(_, after)| after);
    }
    out + rest
}

/// `#rgb` or `#rrggbb`.
fn hex(value: &str) -> Option<Color32> {
    let digits = value.strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(digits, 16).ok()?;
    let [r, g, b] = match digits.len() {
        3 => [n >> 8, n >> 4 & 15, n & 15].map(|d| d as u8 * 17),
        6 => [n >> 16, n >> 8, n].map(|d| d as u8),
        _ => return None,
    };
    Some(Color32::from_rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_css_sets_every_color() {
        let (mut t, problems) = Theme::default().with(DEFAULT);
        assert_eq!(problems, [""; 0]);
        for name in ["crust", "mantle", "base", "surface0", "surface1", "overlay0", "overlay1", "subtext0", "text", "mauve", "blue", "green", "peach", "red"] {
            assert_ne!(*t.color_mut(name).unwrap(), Color32::default(), "{name}");
        }
        assert_eq!((t.mauve, t.radius), (Color32::from_rgb(0xcb, 0xa6, 0xf7), CornerRadius::ZERO));
    }

    #[test]
    fn user_css_overrides_only_what_it_sets() {
        let default = Theme::default().with(DEFAULT).0;
        let (t, problems) = default.with("/* --red: #000; */ :root { --mauve: #D3869B; --blue:#fa0; --radius: 6px; --text: teal; --nope: #fff; --green: #+12345 } a:hover { color: red } /* open");
        let want = Theme { mauve: Color32::from_rgb(0xd3, 0x86, 0x9b), blue: Color32::from_rgb(0xff, 0xaa, 0), radius: CornerRadius::same(6), ..default };
        assert_eq!(t, want);
        assert_eq!(problems, ["can't read --text: teal", "unknown variable --nope", "can't read --green: #+12345"]);
        assert_eq!(default.with("").0, default);
    }
}
