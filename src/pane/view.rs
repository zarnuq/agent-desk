//! The sessions' screens: one, all of them in a grid, or two compared, and what gets the
//! person's input.

use super::session::{message, Screen};
use super::theme::theme;
use super::{App, Mode};

use eframe::egui::{self, Align2, CornerRadius, CursorIcon, EventFilter, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

const CAPTION: f32 = 26.0;

impl App {
    /// The sessions Take over acts on: the open one, or both sides when mirrored and
    /// the other one runs (a stopped one can't be taken over, nor handed back).
    pub(super) fn controlled(&self) -> Vec<usize> {
        match self.other_index() {
            Some(other) if self.mode == Mode::Compare && self.compare.mirror && self.sessions[other].running => vec![self.cur, other],
            _ => vec![self.cur],
        }
    }

    pub(super) fn in_control(&self) -> bool {
        self.controlled().iter().all(|&i| self.sessions[i].manual)
    }

    pub(super) fn view(&mut self, ui: &mut egui::Ui) {
        let other = self.other_index();
        for (i, s) in self.sessions.iter().enumerate() {
            s.vnc.set_visible(match self.mode {
                Mode::Single => i == self.cur,
                Mode::Grid => true,
                Mode::Compare => i == self.cur || Some(i) == other,
            });
        }
        let driven = if self.mode != Mode::Grid && self.in_control() { self.controlled() } else { Vec::new() };
        self.input.retarget(driven.into_iter().map(|i| (self.sessions[i].root.clone(), self.sessions[i].vnc.clone())).collect());
        let area = ui.available_rect_before_wrap();
        match (self.mode, other) {
            (Mode::Grid, _) => self.grid(ui, area),
            (Mode::Compare, Some(other)) => self.compare(ui, area, other),
            (Mode::Compare, None) => message(ui, area, "Start a second session with + to compare it with this one."),
            (Mode::Single, _) => {
                let screen = self.sessions[self.cur].paint(ui, area);
                self.drive(ui, screen.as_slice());
            }
        }
    }

    /// Outline the screens under the person's control and forward input over them.
    fn drive(&mut self, ui: &mut egui::Ui, screens: &[Screen]) {
        self.input.keys = false;
        if !self.input.active() {
            return;
        }
        // Input is placed by the screen under the pointer; a drag stays with the one it began on.
        let ctx = ui.ctx().clone();
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let mut hovered = false;
        for (i, s) in screens.iter().enumerate() {
            let response = ui.interact(s.rect, ui.scope_id().with(("screen", i)), Sense::click_and_drag());
            ui.painter().rect_stroke(s.rect.expand(1.0), CornerRadius::ZERO, Stroke::new(2.0, theme().mauve), StrokeKind::Outside);
            // Keyboard focus goes to the view when it is pressed or nothing else holds it
            // (the runner field keeps its keys), Tab, arrows and Escape included.
            let pressed = response.is_pointer_button_down_on();
            ctx.memory_mut(|m| {
                if pressed || m.focused().is_none() {
                    m.request_focus(response.id);
                }
                if m.has_focus(response.id) {
                    m.set_focus_lock_filter(
                        response.id,
                        EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                    );
                    self.input.keys = true;
                }
            });
            hovered |= response.hovered();
            if !self.input.captured && pointer.is_some_and(|p| s.rect.contains(p)) {
                self.on_screen = i;
            }
        }
        let Some(screen) = screens.get(self.on_screen).or(screens.first()).copied() else {
            self.input.release();
            return;
        };
        if hovered {
            ctx.set_cursor_icon(CursorIcon::None); // the desktop draws its own cursor
        }
        self.input.forward(&ctx, ui.layer_id(), screen);
    }

    /// Every running session, live. A click opens its tab.
    fn grid(&mut self, ui: &mut egui::Ui, area: Rect) {
        let live: Vec<usize> = (0..self.sessions.len()).filter(|&i| self.sessions[i].running).collect();
        if live.is_empty() {
            message(ui, area, "No session is running. Start one with +.");
            return;
        }
        let columns = (live.len() as f32).sqrt().ceil() as usize;
        let rows = live.len().div_ceil(columns);
        let cell = area.size() / Vec2::new(columns as f32, rows as f32);
        let mut open = None;
        for (n, i) in live.into_iter().enumerate() {
            let at = area.min + Vec2::new((n % columns) as f32, (n / columns) as f32) * cell;
            let tile = Rect::from_min_size(at, cell).shrink(6.0);
            let response = ui.interact(tile, ui.scope_id().with(("tile", i)), Sense::click());
            ui.painter().rect_filled(tile, CornerRadius::ZERO, theme().mantle);
            self.captioned(ui, i, tile, 4.0);
            let edge = if response.hovered() { theme().mauve } else { theme().surface1 };
            ui.painter().rect_stroke(tile, CornerRadius::ZERO, Stroke::new(1.0, edge), StrokeKind::Inside);
            if response.clicked() {
                open = Some(i);
            }
        }
        if let Some(i) = open {
            self.select(i);
        }
    }

    /// Two sessions side by side (stacked in a tall pane), their differences marked on both.
    fn compare(&mut self, ui: &mut egui::Ui, area: Rect, other: usize) {
        let (left, right) = if area.width() >= area.height() {
            area.split_left_right_at_fraction(0.5)
        } else {
            area.split_top_bottom_at_fraction(0.5)
        };
        let screens: Vec<Screen> = [(self.cur, left), (other, right)].into_iter().filter_map(|(i, half)| self.captioned(ui, i, half.shrink(4.0), 0.0)).collect();
        if screens.len() == 2 {
            self.compare.mark(ui, &screens, &self.sessions[self.cur], &self.sessions[other]);
        } else {
            self.compare.difference = None;
        }
        self.drive(ui, &screens);
    }

    /// A session's name and state, and its screen below them.
    fn captioned(&mut self, ui: &egui::Ui, i: usize, area: Rect, margin: f32) -> Option<Screen> {
        let s = &mut self.sessions[i];
        let (caption, screen) = area.split_top_bottom_at_y(area.min.y + CAPTION);
        let painter = ui.painter().with_clip_rect(caption);
        let left = caption.left_center() + Vec2::new(8.0, 0.0);
        painter.rect_filled(Rect::from_center_size(left + Vec2::new(4.0, 0.0), Vec2::splat(8.0)), CornerRadius::ZERO, s.color());
        let label = |at: Pos2, text: &str, size: f32, color| painter.text(at, Align2::LEFT_CENTER, text, FontId::proportional(size), color);
        let name = label(left + Vec2::new(14.0, 0.0), &s.name, 14.0, theme().text);
        label(name.right_center() + Vec2::new(10.0, 0.0), &s.headline().0, 12.5, theme().overlay1);
        s.paint(ui, screen.shrink(margin))
    }
}
