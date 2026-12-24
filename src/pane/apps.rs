//! The Apps menu: every visible `.desktop` entry in the XDG data dirs, as a name and a
//! shell command.

use super::icons;
use super::theme::theme;
use crate::util::env_dir;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Button, Color32, ColorImage, Image, Key, RichText, ScrollArea, TextEdit, TextureHandle, TextureOptions, Vec2};

/// Drawn at ICON_SIZE points, rendered at twice that for HiDPI.
const ICON_SIZE: f32 = 18.0;
const ICON_PX: u32 = 36;

#[derive(Default)]
pub struct Menu {
    /// Read when the menu opens.
    apps: Vec<DesktopApp>,
    filter: String,
    /// Which of the shown ones Enter starts.
    picked: usize,
    /// Icon name -> texture (None: not found or unreadable), filled a few per frame.
    icons: HashMap<String, Option<TextureHandle>>,
    themes: Vec<String>,
}

impl Menu {
    /// The button and, while open, its menu; the command of the app picked in it.
    pub fn button(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let menu = ui.menu_button("Apps…", |ui| self.pick(ui));
        if menu.response.clicked() {
            self.apps.clear(); // re-read on every open: new installs show up
        }
        menu.inner.flatten()
    }

    fn pick(&mut self, ui: &mut egui::Ui) -> Option<String> {
        if self.apps.is_empty() {
            self.apps = load();
            self.themes = icons::theme_chain();
            self.picked = 0;
        }
        let steps = ui.input(|i| i.num_presses(Key::ArrowDown) as isize - i.num_presses(Key::ArrowUp) as isize);
        let field = ui.add(TextEdit::singleline(&mut self.filter).hint_text("Filter").desired_width(260.0).margin(Vec2::new(8.0, 5.0)));
        field.request_focus();
        if field.changed() {
            self.picked = 0;
        }
        // Name matches before command-only ones ("kitty" lists kitty before btop's `kitty -e`).
        let q = self.filter.trim().to_lowercase();
        let mut shown: Vec<&DesktopApp> = self.apps.iter().filter(|a| matches(a, &q)).collect();
        shown.sort_by_key(|a| !a.name.to_lowercase().contains(&q));
        // The filter holds focus while the menu is open, so Enter is meant for it.
        self.picked = self.picked.saturating_add_signed(steps).min(shown.len().saturating_sub(1));
        let mut chosen = shown.get(self.picked).filter(|_| ui.input(|i| i.key_pressed(Key::Enter))).copied();
        let mut budget = 6; // icon decodes per frame, so opening the menu never stalls
        // No icon: a transparent square of the same size keeps the names aligned.
        let blank = self.icons.entry("\0blank".into()).or_insert_with(|| {
            Some(ui.ctx().load_texture("app-icon-blank", ColorImage::filled([1, 1], Color32::TRANSPARENT), TextureOptions::LINEAR))
        });
        let blank = blank.clone().expect("blank texture");
        ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            if shown.is_empty() {
                ui.label(RichText::new("no matching apps").color(theme().overlay0));
            }
            for (i, app) in shown.into_iter().enumerate() {
                if !self.icons.contains_key(&app.icon) && budget > 0 {
                    budget -= 1;
                    let pixels = icons::find(&app.icon, &self.themes).and_then(|p| icons::render(&p, ICON_PX));
                    let texture = pixels.map(|rgba| {
                        let image = ColorImage::from_rgba_unmultiplied([ICON_PX as usize; 2], &rgba);
                        ui.ctx().load_texture(format!("app-icon-{}", app.icon), image, TextureOptions::LINEAR)
                    });
                    self.icons.insert(app.icon.clone(), texture);
                }
                let icon = self.icons.get(&app.icon).and_then(Option::as_ref).unwrap_or(&blank);
                let button = Button::image_and_text(Image::new(icon).fit_to_exact_size(Vec2::splat(ICON_SIZE)), &app.name);
                let hover = if app.comment.is_empty() { app.command.clone() } else { format!("{}\n{}", app.comment, app.command) };
                let entry = ui.add(button.selected(i == self.picked).frame_when_inactive(i == self.picked)).on_hover_text(hover);
                if entry.clicked() {
                    chosen = Some(app);
                }
                if steps != 0 && i == self.picked {
                    entry.scroll_to_me(None);
                }
            }
        });
        if budget == 0 {
            ui.ctx().request_repaint(); // more icons to decode
        }
        let command = chosen?.command.clone();
        self.filter.clear();
        ui.close();
        Some(command)
    }
}

#[derive(Debug, PartialEq)]
pub struct DesktopApp {
    pub name: String,
    /// For `sh -c`: Exec with its field codes removed (`kitty -e …` when Terminal=true).
    pub command: String,
    pub comment: String,
    /// The Icon= value: a theme icon name or an absolute path.
    pub icon: String,
}

/// `$XDG_DATA_HOME`, then each of `$XDG_DATA_DIRS`: the first file with a given name wins.
pub fn data_dirs() -> Vec<PathBuf> {
    let system = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(env_dir("XDG_DATA_HOME", ".local/share")).chain(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from)).collect()
}

fn load() -> Vec<DesktopApp> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for dir in data_dirs().iter().map(|d| d.join("applications")) {
        let mut files = Vec::new();
        collect(&dir, &dir, &mut files);
        for (id, path) in files {
            if !seen.insert(id) {
                continue; // shadowed by an earlier dir (a user override, or a hide)
            }
            if let Some(app) = fs::read_to_string(&path).ok().and_then(|t| parse(&t)) {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps.dedup_by(|a, b| a.name == b.name && a.command == b.command);
    apps
}

/// (desktop id, path) for every .desktop under `dir`; subdirectory names join
/// the id with '-' (`kde4/foo.desktop` is `kde4-foo.desktop`).
fn collect(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        if path.is_dir() {
            collect(base, &path, out);
        } else if path.extension().is_some_and(|x| x == "desktop") {
            let id = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().replace('/', "-");
            out.push((id, path));
        }
    }
}

/// The [Desktop Entry] group of one file, or None for anything a launcher
/// wouldn't list (not an Application, NoDisplay, Hidden, no Exec).
fn parse(text: &str) -> Option<DesktopApp> {
    let (mut name, mut exec, mut comment, mut icon) = (None, None, String::new(), String::new());
    let (mut terminal, mut in_entry) = (false, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            if in_entry {
                break; // actions and other groups come after
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "Type" if value != "Application" => return None,
            "NoDisplay" | "Hidden" if value == "true" => return None,
            "Name" => name = Some(value.to_owned()),
            "Exec" => exec = Some(value.to_owned()),
            "Comment" => comment = value.to_owned(),
            "Icon" => icon = value.to_owned(),
            "Terminal" => terminal = value == "true",
            _ => {}
        }
    }
    let command = strip_field_codes(&exec?);
    if command.is_empty() {
        return None;
    }
    Some(DesktopApp {
        name: name.filter(|n| !n.is_empty())?,
        command: if terminal { format!("kitty -e {command}") } else { command },
        comment,
        icon,
    })
}

/// Exec with no files to open: `%f %F %u %U %i %c %k` and the deprecated codes
/// dropped, `%%` kept as `%`.
fn strip_field_codes(exec: &str) -> String {
    let mut out = String::new();
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        if c != '%' || chars.next() == Some('%') {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A lower-case query against the name and the command.
fn matches(app: &DesktopApp, query: &str) -> bool {
    app.name.to_lowercase().contains(query) || app.command.to_lowercase().contains(query)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_entry_group_only() {
        let app = parse(
            "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\nComment=Browse\nExec=firefox %u\n\
             [Desktop Action new]\nName=New Window\nExec=firefox --new-window %u\n",
        )
        .unwrap();
        assert_eq!(app, DesktopApp { name: "Firefox".into(), command: "firefox".into(), comment: "Browse".into(), icon: String::new() });
    }

    #[test]
    fn skips_what_launchers_hide() {
        assert!(parse("[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n").is_none());
        assert!(parse("[Desktop Entry]\nType=Link\nName=X\nURL=https://x\n").is_none());
        assert!(parse("[Desktop Entry]\nType=Application\nName=X\nHidden=true\nExec=x\n").is_none());
        assert!(parse("[Desktop Entry]\nType=Application\nName=X\n").is_none());
    }

    #[test]
    fn terminal_apps_and_field_codes() {
        let app = parse("[Desktop Entry]\nName=htop\nExec=htop %F\nTerminal=true\n").unwrap();
        assert_eq!(app.command, "kitty -e htop");
        assert_eq!(strip_field_codes("sh -c 'echo 100%%' %U"), "sh -c 'echo 100%'");
    }

    #[test]
    fn filter() {
        let app = DesktopApp { name: "GNU Image Manipulation".into(), command: "gimp-2.10".into(), comment: String::new(), icon: String::new() };
        assert!(matches(&app, "gimp") && matches(&app, "image") && matches(&app, "") && !matches(&app, "krita"));
    }
}
