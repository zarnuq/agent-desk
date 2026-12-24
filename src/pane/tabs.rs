//! The two rows on top: a tab per session, and the open session's desktops and windows.

use super::session::Window;
use super::theme::theme;
use super::{row, App, Mode, NARROW};
use crate::util::{check_name, MAIN};

use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Key, Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Vec2};

/// A name or a × that shows its frame only under the pointer or the keyboard's focus.
fn plain(text: &str, color: Color32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(color)).frame_when_inactive(false)
}

/// A tab's or a window's box.
fn chip<R>(ui: &mut egui::Ui, fill: Color32, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    egui::Frame::new().fill(fill).inner_margin(Margin::symmetric(4, 3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.spacing_mut().button_padding = Vec2::new(4.0, 2.0);
        add(ui)
    })
}

impl App {
    pub(super) fn title_row(&mut self, ui: &mut egui::Ui, busy: bool) {
        let narrow = ui.available_width() < NARROW;
        row(ui, 28.0, Layout::right_to_left(Align::Center), |ui| {
            let s = self.session();
            let on = s.running || s.broken;
            let state = if s.broken { "broken" } else if on { "on" } else { "off" };
            let toggle = ui.add_enabled(!busy, Toggle(on)).on_hover_text(if on { "Stop this session's desktop and its apps" } else { "Start this session's desktop" });
            ui.label(RichText::new(format!("{} {state}", s.name)).color(theme().text));
            if toggle.clicked() {
                self.act(ui.ctx(), &[if on { "stop" } else { "start" }], false);
            }
            if busy {
                ui.spinner();
            }
            if !narrow {
                ui.add_space(8.0);
                for (mode, label, hint) in [
                    (Mode::Compare, "Compare", "Two sessions side by side, differences marked"),
                    (Mode::Grid, "Grid", "Every running session at once"),
                    (Mode::Single, "Single", "One session"),
                ] {
                    ui.selectable_value(&mut self.mode, mode, label).on_hover_text(hint);
                }
                ui.add_space(8.0);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                if ui.available_width() > 300.0 {
                    ui.label(RichText::new("Agent desk").strong().size(16.0).color(theme().text));
                }
                // The + stays in sight however many tabs there are.
                let room = (ui.available_width() - 48.0).max(0.0);
                ScrollArea::horizontal().max_width(room).show(ui, |ui| row(ui, 28.0, Layout::left_to_right(Align::Center), |ui| self.tabs(ui, busy)));
                ui.add_enabled_ui(!busy, |ui| {
                    let menu = ui.menu_button("+", |ui| self.new_session(ui));
                    if menu.response.on_hover_text("New session").clicked() {
                        self.new_name = (2..).map(|n| format!("s{n}")).find(|n| self.index_of(n).is_none()).unwrap_or_default();
                    }
                });
            });
        });
    }

    fn tabs(&mut self, ui: &mut egui::Ui, busy: bool) {
        let (mut open, mut remove) = (None, None);
        let reveal = std::mem::take(&mut self.reveal);
        for (i, s) in self.sessions.iter().enumerate() {
            let selected = i == self.cur; // in the grid too: the toolbar is about this one
            let tab = chip(ui, if selected { theme().surface1 } else { theme().surface0 }, |ui| {
                ui.add_space(2.0);
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().rect_filled(dot, CornerRadius::ZERO, s.color());
                let color = if selected { theme().text } else if s.running { theme().subtext0 } else { theme().overlay1 };
                let key = if i < 9 { format!("Ctrl+Alt+{}, ", i + 1) } else { String::new() };
                if ui.add(plain(&s.name, color)).on_hover_text(format!("{}\n{key}next and previous: Ctrl+Alt+PageDown, PageUp", s.headline().0)).clicked() {
                    open = Some(i);
                }
                if !s.running && !s.broken && s.name != MAIN {
                    let gone = ui.add_enabled(!busy, plain("\u{d7}", theme().overlay1));
                    if gone.on_hover_text("Remove this stopped session and its logs (browser profiles stay)").clicked() {
                        remove = Some(s.name.clone());
                    }
                }
            });
            if selected && reveal {
                tab.response.scroll_to_me(None);
            }
        }
        if let Some(i) = open {
            self.select(i);
        }
        if let Some(name) = remove {
            self.commands.run(ui.ctx(), &self.base, &name, &["remove"], false);
        }
    }

    fn new_session(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("New session").strong());
        ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text("name").desired_width(180.0)).request_focus();
        let name = self.new_name.trim().to_owned();
        let problem = check_name(&name).err().map(|_| "a-z 0-9 - _, at most 24").or(self.index_of(&name).map(|_| "already there"));
        if let Some(p) = problem.filter(|_| !name.is_empty()) {
            ui.label(RichText::new(p).color(theme().peach));
        }
        let go = ui.add_enabled(problem.is_none(), egui::Button::new("Start")).clicked();
        if problem.is_none() && (go || ui.input(|i| i.key_pressed(Key::Enter))) {
            self.commands.run(ui.ctx(), &self.base, &name, &["start"], false);
            self.open_next = Some(name);
            ui.close();
        }
    }

    /// The open session's desktops in use, each with its windows. A desktop's number
    /// shows it; a window's chip focuses it, × asks it to close (terminals and other
    /// apps with no close button of their own), and a right click sends it elsewhere.
    pub(super) fn windows_row(&mut self, ui: &mut egui::Ui, busy: bool) {
        let s = self.session();
        let (name, current, live) = (s.name.clone(), s.desktop(), s.running && !busy);
        let windows = if s.running { s.windows() } else { Vec::new() };
        self.closing.retain(|(of, id), at| at.elapsed() < Duration::from_secs(5) && (*of != name || windows.iter().any(|w| w.id == *id)));
        let mut action: Option<Vec<String>> = None;
        let mut act = |command: &str, args: &[i64]| action = Some(std::iter::once(command.to_owned()).chain(args.iter().map(i64::to_string)).collect());
        for desktop in desktops_shown(&windows, current) {
            let here = Some(desktop) == current;
            let number = egui::Button::new(RichText::new(desktop.to_string()).strong().color(if here { theme().base } else { theme().subtext0 }))
                .fill(if here { theme().mauve } else { theme().mantle })
                .small();
            if ui.add_enabled(live, number).on_hover_text(format!("Show desktop {desktop}")).clicked() {
                act("desktop", &[desktop]);
            }
            for w in windows.iter().filter(|w| w.desktop == desktop) {
                let key = (name.clone(), w.id);
                let closing = self.closing.contains_key(&key);
                chip(ui, theme().surface0, |ui| {
                    let color = if closing || !here { theme().overlay1 } else if w.focused { theme().mauve } else { theme().subtext0 };
                    let title = if closing { format!("{} (closing…)", w.title) } else { w.title.clone() };
                    let label = ui.add_enabled(live, plain(&title, color));
                    label.context_menu(|ui| {
                        for to in (1..=9).filter(|d| *d != desktop) {
                            if ui.button(format!("Send to desktop {to}")).clicked() {
                                act("send", &[w.id, to]);
                                ui.close();
                            }
                        }
                    });
                    if label.on_hover_text("Focus this window; right click to send it to another desktop").clicked() {
                        act("focus", &[w.id]);
                    }
                    if ui.add_enabled(live && !closing, plain("\u{d7}", theme().overlay1)).on_hover_text("Close this window").clicked() {
                        self.closing.insert(key, Instant::now());
                        act("close", &[w.id]);
                    }
                });
            }
            ui.add_space(6.0);
        }
        if let Some(args) = action {
            self.act(ui.ctx(), &args, true);
        }
    }
}

/// Desktops worth a button: those with windows, the current one, and the next free one.
fn desktops_shown(windows: &[Window], current: Option<i64>) -> Vec<i64> {
    let used = |d: &i64| Some(*d) == current || windows.iter().any(|w| w.desktop == *d);
    let free = (1..=9).find(|d| !used(d));
    (1..=9).filter(|d| used(d) || Some(*d) == free).collect()
}

/// A flat on/off switch (no rounding, like the rest of the desktop).
struct Toggle(bool);

impl egui::Widget for Toggle {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(38.0, 20.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let t = ui.ctx().animate_bool(response.id, self.0);
            let track = if self.0 { theme().mauve } else { theme().surface1 };
            ui.painter().rect_filled(rect, CornerRadius::ZERO, if response.hovered() { track.gamma_multiply(1.1) } else { track });
            let knob = Rect::from_min_size(
                Pos2::new(egui::lerp((rect.left() + 3.0)..=(rect.right() - 17.0), t), rect.top() + 3.0),
                Vec2::splat(14.0),
            );
            ui.painter().rect_filled(knob, CornerRadius::ZERO, if self.0 { theme().base } else { theme().text });
            if response.has_focus() {
                ui.painter().rect_stroke(rect.expand(2.0), CornerRadius::ZERO, Stroke::new(1.0, theme().text), StrokeKind::Outside);
            }
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::{desktops_shown, Window};

    #[test]
    fn desktops_in_use_plus_one_free() {
        let on = |desktop| Window { id: 1, title: String::new(), focused: false, desktop };
        assert_eq!(desktops_shown(&[], Some(1)), [1, 2]);
        assert_eq!(desktops_shown(&[on(1), on(4)], Some(1)), [1, 2, 4]);
        assert_eq!(desktops_shown(&[on(1)], Some(9)), [1, 2, 9]);
        assert_eq!(desktops_shown(&(1..=9).map(on).collect::<Vec<_>>(), None).len(), 9);
    }
}
