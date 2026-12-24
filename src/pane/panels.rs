//! The panels beside the view: what was done in the session, and its logs.

use super::session::{tail, Session};
use super::theme::theme;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, text::LayoutJob, ComboBox, FontId, Label, RichText, ScrollArea, TextFormat};

fn local_time(epoch: f64) -> String {
    let secs = epoch as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

pub fn history(ui: &mut egui::Ui, session: &Session) {
    ui.add_space(6.0);
    ui.label(RichText::new("History").strong().size(15.0));
    ui.add_space(6.0);
    if session.activity.is_empty() {
        ui.label(RichText::new("Nothing yet.").color(theme().overlay1));
        return;
    }
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for a in session.activity.iter().rev() {
            ui.horizontal_top(|ui| {
                ui.label(RichText::new(local_time(a.t)).monospace().color(theme().overlay1));
                let mut job = LayoutJob::default();
                let mut add = |text: &str, color| job.append(text, 0.0, TextFormat { font_id: FontId::proportional(13.5), color, ..Default::default() });
                if a.who == "you" {
                    add("You ", theme().blue);
                }
                add(&a.text, if a.who == "system" { theme().overlay1 } else { theme().text });
                if let Some(e) = &a.error {
                    add(&format!("  refused: {e}"), theme().red);
                }
                let label = ui.add(Label::new(job).wrap());
                if let Some(by) = &a.by {
                    label.on_hover_text(format!("by {by}"));
                }
            });
            ui.add_space(2.0);
        }
    });
}

pub struct Logs {
    pub shown: bool,
    name: String,
    /// The file `text` is the end of.
    read: PathBuf,
    text: String,
    next_read: Instant,
}

impl Default for Logs {
    fn default() -> Self {
        Self { shown: false, name: "supervisor.log".into(), read: PathBuf::new(), text: String::new(), next_read: Instant::now() }
    }
}

impl Logs {
    pub fn show(&mut self, ui: &mut egui::Ui, session: &Session) {
        let files = fs::read_dir(&session.root).into_iter().flatten().flatten();
        let mut names: Vec<String> = files.map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".log")).collect();
        names.sort();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").strong());
            ComboBox::from_id_salt("log-file").selected_text(&self.name).show_ui(ui, |ui| {
                for name in names {
                    ui.selectable_value(&mut self.name, name.clone(), name);
                }
            });
            ui.label(RichText::new(session.root.join(&self.name).display().to_string()).color(theme().overlay1));
        });
        let path = session.root.join(&self.name);
        if path != self.read || Instant::now() >= self.next_read {
            self.text = tail(&path, 64 * 1024);
            self.read = path;
            self.next_read = Instant::now() + Duration::from_secs(1);
        }
        ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            ui.label(RichText::new(if self.text.is_empty() { "(empty)" } else { &self.text }).monospace().color(theme().subtext0));
        });
    }
}
