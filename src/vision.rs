//! Screen-level checks on the client side: wait-idle, compare, OCR, find-text.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use image::{imageops, GrayImage, Luma, Rgb, RgbImage};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use serde_json::Value;

use crate::util::{get_str, request, request_at, run_checked, runtime, which};

pub enum Where {
    Screen,
    Window(i64),
    Region([i64; 4]),
}

/// A fresh screenshot of the output (or one window, or a region X Y W H) plus
/// its screen offset. Goes through the supervisor like `shot`.
pub fn capture(at: &Where) -> Result<(RgbImage, (i64, i64))> {
    let path = runtime().join(format!("capture-{}.ppm", std::process::id()));
    let mut args: Vec<String> = match at {
        Where::Screen => vec![],
        Where::Window(id) => vec!["--window".into(), id.to_string()],
        Where::Region(r) => std::iter::once("--region".to_owned()).chain(r.iter().map(|v| v.to_string())).collect(),
    };
    args.push(path.display().to_string());
    let image = request("shot", &args).and_then(|_| Ok(image::open(&path)?.to_rgb8()));
    let _ = std::fs::remove_file(&path);
    let image = image?;
    let offset = match at {
        Where::Screen => (0, 0),
        Where::Region(r) => (r[0], r[1]),
        Where::Window(id) => {
            let list = request("windows", &[])?;
            let w = list["windows"]
                .as_array()
                .and_then(|ws| ws.iter().find(|w| w["id"].as_i64() == Some(*id)).cloned())
                .ok_or_else(|| anyhow!("window {id} is gone"))?;
            (w["x"].as_i64().unwrap_or(0), w["y"].as_i64().unwrap_or(0))
        }
    };
    Ok((image, offset))
}

fn differs(a: &Rgb<u8>, b: &Rgb<u8>, level: u8) -> bool {
    (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0) > level
}

/// Share of pixels whose largest channel difference exceeds `level`.
pub fn changed_fraction(a: &RgbImage, b: &RgbImage, level: u8) -> f64 {
    if a.dimensions() != b.dimensions() {
        return 1.0;
    }
    let changed = a.pixels().zip(b.pixels()).filter(|(p, q)| differs(p, q, level)).count();
    changed as f64 / (a.width() as f64 * a.height() as f64)
}

/// Until the screen has stopped changing for `quiet` seconds. A caret blink
/// changes a few hundred pixels, so a small threshold of change counts as still.
pub fn wait_idle(at: &Where, timeout: f64, quiet: f64, threshold: f64) -> Result<String> {
    let start = crate::util::monotonic();
    let mut previous: Option<RgbImage> = None;
    let mut still_since: Option<f64> = None;
    loop {
        let (frame, _) = capture(at)?;
        let now = crate::util::monotonic();
        if previous.as_ref().is_some_and(|p| changed_fraction(p, &frame, 0) <= threshold) {
            let since = *still_since.get_or_insert(now);
            if now - since >= quiet {
                return Ok(format!("idle after {:.1} s", now - start));
            }
        } else {
            still_since = None;
        }
        if now - start > timeout {
            bail!("screen still changing after {} s", crate::util::py_float(timeout).trim_end_matches(".0"));
        }
        previous = Some(frame);
        crate::util::sleep(0.1);
    }
}

/// Visual regression check: fraction of pixels that differ by more than `level`
/// (per channel; absorbs antialiasing noise). Writes a diff image (changes in red
/// over a dimmed copy of A) when asked. Returns (report, over tolerance).
pub fn compare(a: &str, b: &str, tolerance: f64, level: u8, diff: Option<&str>) -> Result<(String, bool)> {
    let a = image::open(a)?.to_rgb8();
    let b = image::open(b)?.to_rgb8();
    let fraction = changed_fraction(&a, &b, level);
    if let Some(out) = diff {
        if a.dimensions() == b.dimensions() {
            diff_image(&a, &b, level)?.save(out)?;
        }
    }
    let note = if a.dimensions() == b.dimensions() {
        String::new()
    } else {
        format!(" (sizes differ: {:?} vs {:?})", a.dimensions(), b.dimensions())
    };
    Ok((format!("{fraction:.5} of pixels differ{note}"), fraction > tolerance))
}

/// Changes in red over a dimmed copy of A.
pub fn diff_image(a: &RgbImage, b: &RgbImage, level: u8) -> Result<RgbImage> {
    if a.dimensions() != b.dimensions() {
        bail!("no diff image: sizes differ ({:?} vs {:?})", a.dimensions(), b.dimensions());
    }
    let mut img = RgbImage::new(a.width(), a.height());
    for ((o, p), q) in img.pixels_mut().zip(a.pixels()).zip(b.pixels()) {
        *o = if differs(p, q, level) { Rgb([255, 0, 0]) } else { Rgb(p.0.map(|c| (c as f32 * 0.4) as u8)) };
    }
    Ok(img)
}

/// Black out X Y W H (a clock, a caret) before comparing.
pub fn blank(image: &mut RgbImage, [x, y, w, h]: &[i64; 4]) {
    let clamp = |v: i64, max: u32| v.clamp(0, max as i64) as u32;
    let (x1, y1) = (clamp(x.saturating_add(*w), image.width()), clamp(y.saturating_add(*h), image.height()));
    for py in clamp(*y, image.height())..y1 {
        for px in clamp(*x, image.width())..x1 {
            image.put_pixel(px, py, Rgb([0, 0, 0]));
        }
    }
}

/// One session at one moment, for `diff`.
pub struct Snapshot {
    pub image: RgbImage,
    windows: Vec<String>,
}

pub fn snapshot(root: &Path) -> Result<Snapshot> {
    let path = root.join(format!("capture-{}.ppm", std::process::id()));
    let image = request_at(root, "shot", &[path.display().to_string()]).and_then(|_| Ok(image::open(&path)?.to_rgb8()));
    let _ = std::fs::remove_file(&path);
    let list = request_at(root, "windows", &[])?;
    // Ids are per session, so windows are told apart by what they are.
    let mut windows: Vec<String> = list["windows"].as_array().into_iter().flatten().map(describe_window).collect();
    windows.sort();
    Ok(Snapshot { image: image?, windows })
}

fn describe_window(w: &Value) -> String {
    format!("{} \"{}\" {}x{} at {},{} on desktop {}", get_str(w, "appId"), get_str(w, "title"), w["width"], w["height"], w["x"], w["y"], w["desktop"])
}

/// What only one of two lists holds, counting repeats: `- ` for a's, `+ ` for b's.
fn only_in_one(a: &[String], b: &[String]) -> Vec<String> {
    let mut rest = b.to_vec();
    let mut out = Vec::new();
    for item in a {
        match rest.iter().position(|r| r == item) {
            Some(i) => drop(rest.remove(i)),
            None => out.push(format!("- {item}")),
        }
    }
    out.extend(rest.into_iter().map(|r| format!("+ {r}")));
    out
}

/// The box around every differing pixel: x, y, width, height.
fn changed_box(a: &RgbImage, b: &RgbImage, level: u8) -> Option<[u32; 4]> {
    let mut found: Option<[u32; 4]> = None;
    for ((x, y, p), q) in a.enumerate_pixels().zip(b.pixels()) {
        if differs(p, q, level) {
            let f = found.get_or_insert([x, y, x, y]);
            *f = [f[0].min(x), f[1].min(y), f[2].max(x), f[3].max(y)];
        }
    }
    found.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0 + 1, y1 - y0 + 1])
}

pub struct Report {
    pub same: bool,
    pub text: String,
}

pub fn diff(name_a: &str, a: &Snapshot, name_b: &str, b: &Snapshot, tolerance: f64, level: u8, text: bool) -> Result<Report> {
    let sized = a.image.dimensions() == b.image.dimensions();
    let fraction = changed_fraction(&a.image, &b.image, level);
    let mut lines = vec![if !sized {
        format!("screen: sizes differ, {:?} vs {:?}", a.image.dimensions(), b.image.dimensions())
    } else {
        let at = changed_box(&a.image, &b.image, level).map(|[x, y, w, h]| format!(", inside {x} {y} {w} {h}")).unwrap_or_default();
        format!("screen: {:.3}% of pixels differ{at}", fraction * 100.0)
    }];
    let mut same = sized && fraction <= tolerance;
    let mut list = |what: &str, a: &[String], b: &[String]| {
        let changes = only_in_one(a, b);
        if changes.is_empty() {
            lines.push(format!("{what}: same"));
        } else {
            same = false;
            lines.push(format!("{what}: differ"));
            lines.extend(changes.into_iter().map(|c| format!("  {c}")));
        }
    };
    list("windows", &a.windows, &b.windows);
    if text {
        let read = |image: &RgbImage| -> Result<Vec<String>> {
            Ok(tesseract(image, &["--psm", "6"])?.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect())
        };
        list("text", &read(&a.image)?, &read(&b.image)?);
    }
    lines.insert(0, if same { format!("same: {name_a} and {name_b}") } else { format!("different: - {name_a}, + {name_b}") });
    Ok(Report { same, text: lines.join("\n") })
}

const OCR_SCALE: u32 = 2;
const OCR_PAD: u32 = 20; // tesseract misses glyphs touching the image edge

/// tesseract's output for IMAGE: dark themes inverted, upscaled, padded.
fn tesseract(image: &RgbImage, options: &[&str]) -> Result<String> {
    if which("tesseract", None).is_none() {
        bail!("missing tesseract (app-text/tesseract)");
    }
    let mut gray: GrayImage = imageops::grayscale(image);
    let mean = gray.pixels().map(|p| p[0] as f64).sum::<f64>() / (gray.width() as f64 * gray.height() as f64).max(1.0);
    if mean < 128.0 {
        imageops::invert(&mut gray);
    }
    let big = imageops::resize(&gray, gray.width() * OCR_SCALE, gray.height() * OCR_SCALE, imageops::FilterType::CatmullRom);
    let mut padded = GrayImage::from_pixel(big.width() + 2 * OCR_PAD, big.height() + 2 * OCR_PAD, Luma([255]));
    imageops::overlay(&mut padded, &big, OCR_PAD as i64, OCR_PAD as i64);
    let path: PathBuf = runtime().join(format!("ocr-{}.png", std::process::id()));
    let result = padded.save(&path).map_err(anyhow::Error::from).and_then(|_| {
        run_checked(Command::new("tesseract").arg(&path).arg("-").args(options), Duration::from_secs(60))
    });
    let _ = std::fs::remove_file(&path);
    Ok(String::from_utf8_lossy(&result?.stdout).into_owned())
}

/// On-screen text in reading order. Spacing is kept, so terminal columns and
/// code indentation survive.
pub fn ocr(at: &Where, psm: i64) -> Result<String> {
    let (image, _) = capture(at)?;
    Ok(tesseract(&image, &["--psm", &psm.to_string(), "-c", "preserve_interword_spaces=1"])?.trim_end().to_owned())
}

fn fold(text: &str) -> String {
    // OCR often drops accents: compare without them.
    text.to_lowercase().nfkd().filter(|c| !is_combining_mark(*c)).collect()
}

/// Screen X Y of TEXT, found by OCR. Errors with `None` when not found.
fn find_text_once(text: &str, window: Option<i64>, all: bool) -> Result<Option<Vec<(i64, i64)>>> {
    let at = window.map(Where::Window).unwrap_or(Where::Screen);
    let (image, (ox, oy)) = capture(&at)?;
    let tsv = tesseract(&image, &["--psm", "11", "tsv"])?;
    let pad = OCR_PAD as i64;
    let mut words: Vec<(String, i64, i64, i64, i64)> = Vec::new();
    for row in tsv.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        if cols.len() == 12 && !cols[11].trim().is_empty() && cols[10].parse::<f64>().is_ok_and(|c| c >= 0.0) {
            let n: Vec<i64> = cols[6..10].iter().filter_map(|v| v.parse().ok()).collect();
            if n.len() == 4 {
                words.push((cols[11].trim().to_owned(), n[0] - pad, n[1] - pad, n[2], n[3]));
            }
        }
    }
    let wanted: Vec<String> = fold(text).split_whitespace().map(str::to_owned).collect();
    let scale = OCR_SCALE as i64;
    let mut matches = Vec::new();
    for i in 0..words.len() {
        let run = &words[i..(i + wanted.len()).min(words.len())];
        if run.len() != wanted.len() || wanted.is_empty() {
            continue;
        }
        // Sparse-text mode puts each word in its own block, so a phrase is words
        // that sit on one baseline, each starting just after the last.
        let on_one_line = run.windows(2).all(|p| {
            let (a, b) = (&p[0], &p[1]);
            let mid = |w: &(String, i64, i64, i64, i64)| w.2 as f64 + w.4 as f64 / 2.0;
            let h = a.4.max(b.4);
            (mid(a) - mid(b)).abs() < h as f64 / 2.0 && (0..2 * h).contains(&(b.1 - (a.1 + a.3)))
        });
        if on_one_line && wanted.iter().zip(run).all(|(want, w)| fold(&w.0).contains(want.as_str())) {
            let left = run.iter().map(|w| w.1).min().unwrap();
            let top = run.iter().map(|w| w.2).min().unwrap();
            let right = run.iter().map(|w| w.1 + w.3).max().unwrap();
            let bottom = run.iter().map(|w| w.2 + w.4).max().unwrap();
            matches.push((ox + (left + right).div_euclid(2 * scale), oy + (top + bottom).div_euclid(2 * scale)));
        }
    }
    if matches.is_empty() {
        return Ok(None);
    }
    if !all {
        matches.truncate(1);
    }
    Ok(Some(matches))
}

/// A blinking caret beside a word can garble it; four shots 0.35 s apart span a
/// whole blink cycle (GTK/Chromium: ~1.2 s). `timeout` keeps trying longer, for
/// content wait-idle can't see coming (network loads).
pub fn find_text(text: &str, window: Option<i64>, all: bool, timeout: f64) -> Result<Vec<(i64, i64)>> {
    let deadline = crate::util::monotonic() + timeout;
    for attempt in 0.. {
        if let Some(found) = find_text_once(text, window, all)? {
            return Ok(found);
        }
        if attempt >= 3 && crate::util::monotonic() > deadline {
            bail!("text {text:?} not found on screen");
        }
        crate::util::sleep(0.35);
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(windows: &[&str]) -> Snapshot {
        Snapshot { image: RgbImage::new(40, 20), windows: windows.iter().map(|w| w.to_string()).collect() }
    }

    #[test]
    fn diff_sees_pixels_windows_and_masks() {
        let (a, mut b) = (shot(&["kitty"]), shot(&["kitty"]));
        assert!(diff("a", &a, "b", &b, 0.002, 24, false).unwrap().same);
        for x in 10..15 {
            b.image.put_pixel(x, 4, Rgb([255, 255, 255]));
        }
        let r = diff("a", &a, "b", &b, 0.002, 24, false).unwrap();
        assert!(!r.same && r.text.contains("inside 10 4 5 1"), "{}", r.text);
        blank(&mut b.image, &[8, 0, 1000, 10]);
        assert!(diff("a", &a, "b", &b, 0.002, 24, false).unwrap().same, "masked");
        let r = diff("a", &a, "b", &shot(&["kitty", "kitty"]), 0.002, 24, false).unwrap();
        assert!(!r.same && r.text.contains("+ kitty"), "a second window counts: {}", r.text);
        assert!(!diff("a", &a, "b", &Snapshot { image: RgbImage::new(41, 20), windows: vec!["kitty".into()] }, 1.0, 24, false).unwrap().same);
    }
}
