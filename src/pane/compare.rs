//! Compare: which session is beside the open one, and where their screens differ.

use super::session::{Screen, Session, FULL_UV, SCREEN};
use super::theme::theme;
use super::App;

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, CornerRadius, Rect, RichText, Stroke, StrokeKind, TextureHandle, Vec2};

/// The result for one pair of frames.
pub struct Difference {
    /// Sessions and frame generations it was made from.
    of: (String, u64, String, u64),
    at: Instant,
    /// None: the desktops have different sizes.
    share: Option<f64>,
    /// x0, y0, x1, y1 around every differing pixel.
    bounds: Option<[usize; 4]>,
    /// Red where they differ, transparent elsewhere.
    overlay: Option<TextureHandle>,
}

pub struct Compare {
    /// The right side as chosen; the open tab is the left one.
    pub other: String,
    show: bool,
    /// Take over and drive both sides at once.
    pub mirror: bool,
    pub difference: Option<Difference>,
}

impl Default for Compare {
    fn default() -> Self {
        Self { other: String::new(), show: true, mirror: false, difference: None }
    }
}

impl Compare {
    /// Outline what differs on both screens.
    pub fn mark(&mut self, ui: &egui::Ui, screens: &[Screen], a: &Session, b: &Session) {
        self.update(ui.ctx(), a, b);
        let Some(d) = self.difference.as_ref().filter(|_| self.show) else { return };
        for s in screens {
            if let Some(tex) = &d.overlay {
                ui.painter().image(tex.id(), s.rect, FULL_UV, Color32::WHITE);
            }
            if let Some([x0, y0, x1, y1]) = d.bounds {
                let at = |x: usize, y: usize| s.rect.min + Vec2::new(x as f32, y as f32) * s.scale;
                let bounds = Rect::from_min_max(at(x0, y0), at(x1, y1)).expand(3.0);
                ui.painter().rect_stroke(bounds, CornerRadius::ZERO, Stroke::new(1.5, theme().red), StrokeKind::Outside);
            }
        }
    }

    /// Look again when either screen changed, at most ten times a second.
    fn update(&mut self, ctx: &egui::Context, a: &Session, b: &Session) {
        let of = (a.name.clone(), a.generation, b.name.clone(), b.generation);
        if let Some(d) = &self.difference {
            if d.of == of {
                return;
            }
            let same_pair = d.of.0 == of.0 && d.of.2 == of.2;
            if let Some(wait) = Duration::from_millis(100).checked_sub(d.at.elapsed()).filter(|_| same_pair) {
                ctx.request_repaint_after(wait);
                return;
            }
        }
        let found = {
            let (fa, fb) = (a.vnc.frame.lock().unwrap(), b.vnc.frame.lock().unwrap());
            (fa.width == fb.width && fa.height == fb.height).then(|| (difference(&fa.pixels, &fb.pixels, fa.width), [fa.width, fa.height]))
        };
        let old = self.difference.take().and_then(|d| d.overlay);
        let mut new = Difference { of, at: Instant::now(), share: None, bounds: None, overlay: None };
        if let Some(((count, bounds, pixels), size)) = found {
            let image = ColorImage::new(size, pixels);
            new.overlay = Some(match old {
                Some(mut tex) => {
                    tex.set(image, SCREEN);
                    tex
                }
                None => ctx.load_texture("difference", image, SCREEN),
            });
            new.share = Some(count as f64 / (size[0] * size[1]).max(1) as f64);
            new.bounds = bounds;
        }
        self.difference = Some(new);
    }
}

impl App {
    /// Compare's right side: the chosen session, else another one, running first.
    pub(super) fn other_index(&self) -> Option<usize> {
        let rest = || (0..self.sessions.len()).filter(|&i| i != self.cur);
        self.index_of(&self.compare.other).filter(|&i| i != self.cur).or_else(|| rest().min_by_key(|&i| !self.sessions[i].running))
    }

    /// Compare's controls and verdict.
    pub(super) fn compare_bar(&mut self, ui: &mut egui::Ui) {
        let Some(other) = self.other_index() else { return };
        ui.label(RichText::new(format!("{} with", self.session().name)).color(theme().subtext0));
        let mut chosen = self.sessions[other].name.clone();
        egui::ComboBox::from_id_salt("compare-with").selected_text(&chosen).show_ui(ui, |ui| {
            for (_, s) in self.sessions.iter().enumerate().filter(|(i, _)| *i != self.cur) {
                ui.selectable_value(&mut chosen, s.name.clone(), &s.name);
            }
        });
        if chosen != self.sessions[other].name {
            self.compare.other = chosen; // only a choice sticks; the automatic pick follows what runs
        }
        ui.toggle_value(&mut self.compare.show, "Mark differences");
        ui.toggle_value(&mut self.compare.mirror, "Drive both")
            .on_hover_text("Take over both sessions and send your mouse and keyboard to each");
        let (verdict, color) = match self.compare.difference.as_ref().map(|d| d.share) {
            None => ("not connected".into(), theme().overlay1),
            Some(None) => ("different desktop sizes".into(), theme().peach),
            Some(Some(0.0)) => ("identical".into(), theme().green),
            Some(Some(x)) => (format!("{} of pixels differ", percent(x)), theme().red),
        };
        ui.label(RichText::new(verdict).strong().color(color));
    }
}

/// How many pixels of two equally large screens differ (any channel by more than
/// `compare`'s default level), the box around them, and an overlay marking them.
fn difference(a: &[Color32], b: &[Color32], width: usize) -> (usize, Option<[usize; 4]>, Vec<Color32>) {
    let red = theme().red;
    let mark = Color32::from_rgba_unmultiplied(red.r(), red.g(), red.b(), 0xb0);
    let mut count = 0;
    let mut bounds: Option<[usize; 4]> = None;
    let mut overlay = vec![Color32::TRANSPARENT; a.len()];
    for (y, (row_a, row_b)) in a.chunks(width).zip(b.chunks(width)).enumerate() {
        if row_a == row_b {
            continue; // most rows, most of the time
        }
        for (x, (p, q)) in row_a.iter().zip(row_b).enumerate() {
            if (0..3).any(|c| p[c].abs_diff(q[c]) > 24) {
                count += 1;
                overlay[y * width + x] = mark;
                let f = bounds.get_or_insert([x, y, x + 1, y + 1]);
                *f = [f[0].min(x), f[1].min(y), f[2].max(x + 1), f[3].max(y + 1)];
            }
        }
    }
    (count, bounds, overlay)
}

/// A share as a percentage that never rounds a real difference to zero.
fn percent(share: f64) -> String {
    match share * 100.0 {
        p if p < 0.01 => "under 0.01%".into(),
        p if p < 1.0 => format!("{p:.2}%"),
        p => format!("{p:.1}%"),
    }
}

#[cfg(test)]
mod tests {
    use super::{difference, percent, Color32};

    #[test]
    fn difference_counts_marks_and_bounds() {
        let a = vec![Color32::BLACK; 12]; // 4 x 3
        let mut b = a.clone();
        assert_eq!((difference(&a, &b, 4).0, difference(&a, &b, 4).1), (0, None));
        b[1] = Color32::WHITE;
        b[7] = Color32::WHITE;
        b[8] = Color32::from_rgb(10, 0, 0); // antialiasing noise
        let (count, bounds, overlay) = difference(&a, &b, 4);
        assert_eq!((count, bounds), (2, Some([1, 0, 4, 2])));
        assert_eq!(overlay.iter().filter(|p| **p != Color32::TRANSPARENT).count(), 2);
        assert_eq!(percent(0.000001), "under 0.01%");
        assert_eq!(percent(0.5), "50.0%");
    }
}
