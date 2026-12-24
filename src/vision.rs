//! Screen-level checks on the client side: wait-idle, compare, OCR, find-text.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use image::{imageops, GrayImage, Luma, Rgb, RgbImage};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use serde_json::Value;

use crate::cli::{missing, usage};
use crate::util::{absolute, connected, get_str, request, request_at, run_checked, runtime, safe_name, which};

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
    let image = connected(request("shot", &args)).and_then(|_| Ok(image::open(&path)?.to_rgb8()));
    let _ = std::fs::remove_file(&path);
    let image = image?;
    let offset = match at {
        Where::Screen => (0, 0),
        Where::Region(r) => (r[0].max(0), r[1].max(0)), // `shot` cuts it to the screen
        Where::Window(id) => {
            let list = request("windows", &[])?;
            let w = list["windows"]
                .as_array()
                .and_then(|ws| ws.iter().find(|w| w["id"].as_i64() == Some(*id)).cloned())
                .ok_or_else(|| anyhow!("window {id} is gone"))?;
            (w["x"].as_i64().unwrap_or(0).max(0), w["y"].as_i64().unwrap_or(0).max(0))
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

/// PATH as an absolute one, if its ending names a kind of image that can be written.
pub fn image_path(path: &str) -> Result<String> {
    let kind = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !matches!(kind.as_str(), "png" | "jpg" | "jpeg" | "ppm") {
        return usage(format!("an image's name must end in .png, .jpg or .ppm, unlike {path:?}"));
    }
    absolute(path)
}

/// Until the screen has stopped changing for `quiet` seconds. A caret blink
/// changes a few hundred pixels, so a small threshold of change counts as still.
pub fn wait_idle(at: &Where, timeout: f64, quiet: f64, threshold: f64) -> Result<String> {
    let start = crate::util::monotonic();
    // The frame it has been still since: a slow fade differs little from one frame to the next.
    let mut still: Option<(RgbImage, f64)> = None;
    loop {
        let (frame, _) = capture(at)?;
        let now = crate::util::monotonic();
        match &still {
            Some((first, since)) if changed_fraction(first, &frame, 0) <= threshold => {
                if now - since >= quiet {
                    return Ok(format!("idle after {:.1} s", now - start));
                }
            }
            _ => still = Some((frame, now)),
        }
        if now - start > timeout {
            bail!("screen still changing after {} s", crate::util::py_float(timeout).trim_end_matches(".0"));
        }
        crate::util::sleep(0.1);
    }
}

/// Visual regression check: fraction of pixels that differ by more than `level`
/// (per channel; absorbs antialiasing noise). Writes a diff image (changes in red
/// over a dimmed copy of A) when asked. Returns (report, over tolerance).
pub fn compare(a: &str, b: &str, tolerance: f64, level: u8, masks: &[[i64; 4]], diff: Option<&str>) -> Result<(String, bool)> {
    let read = |path: &str| {
        let mut image = image::open(path).map_err(|e| anyhow!("{path}: {e}"))?.to_rgb8();
        masks.iter().for_each(|m| blank(&mut image, m));
        Ok::<_, anyhow::Error>(image)
    };
    let (a, b) = (read(a)?, read(b)?);
    let fraction = changed_fraction(&a, &b, level);
    if a.dimensions() != b.dimensions() {
        return Ok((format!("sizes differ: {:?} vs {:?}", a.dimensions(), b.dimensions()), true));
    }
    if let Some(out) = diff {
        write(&diff_image(&a, &b, level)?, out)?;
    }
    let count = (fraction * a.pixels().len() as f64).round();
    Ok((format!("{fraction:.5} of pixels differ ({count}){}", places(&a, &b, level)), fraction > tolerance))
}

/// Save an image, naming the path when that fails.
pub fn write(image: &RgbImage, path: &str) -> Result<()> {
    image.save(path).map_err(|e| anyhow!("{path}: {e}"))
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
    format!("{} {:?} {}x{} at {},{} on desktop {}", safe_name(get_str(w, "appId")), get_str(w, "title"), w["width"], w["height"], w["x"], w["y"], w["desktop"])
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

/// Boxes around what differs, one for each group of changes at least a tile apart, top to bottom.
fn changed_boxes(a: &RgbImage, b: &RgbImage, level: u8) -> Vec<[u32; 4]> {
    const TILE: u32 = 24;
    let (columns, rows) = (a.width().div_ceil(TILE) as usize, a.height().div_ceil(TILE) as usize);
    let mut tiles: Vec<Option<[u32; 4]>> = vec![None; columns * rows];
    let join = |into: &mut Option<[u32; 4]>, [x0, y0, x1, y1]: [u32; 4]| {
        let f = into.get_or_insert([x0, y0, x1, y1]);
        *f = [f[0].min(x0), f[1].min(y0), f[2].max(x1), f[3].max(y1)];
    };
    for ((x, y, p), q) in a.enumerate_pixels().zip(b.pixels()) {
        if differs(p, q, level) {
            join(&mut tiles[(y / TILE) as usize * columns + (x / TILE) as usize], [x, y, x, y]);
        }
    }
    let mut boxes = Vec::new();
    for start in 0..tiles.len() {
        let (mut group, mut todo) = (None, vec![start]);
        while let Some(at) = todo.pop() {
            let Some(found) = tiles[at].take() else { continue };
            join(&mut group, found);
            let (x, y) = (at % columns, at / columns);
            for ny in y.saturating_sub(1)..(y + 2).min(rows) {
                todo.extend((x.saturating_sub(1)..(x + 2).min(columns)).map(|nx| ny * columns + nx));
            }
        }
        boxes.extend(group.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0 + 1, y1 - y0 + 1]));
    }
    boxes
}

/// ", inside X Y W H", or the largest of several places.
fn places(a: &RgbImage, b: &RgbImage, level: u8) -> String {
    const SHOWN: usize = 6;
    let mut boxes = changed_boxes(a, b, level);
    let said = |[x, y, w, h]: &[u32; 4]| format!("{x} {y} {w} {h}");
    match boxes.as_slice() {
        [] => String::new(),
        [one] => format!(", inside {}", said(one)),
        all => {
            let n = all.len();
            boxes.sort_by_key(|[_, _, w, h]| std::cmp::Reverse(w * h));
            boxes.truncate(SHOWN);
            boxes.sort_by_key(|[x, y, ..]| (*y, *x));
            let which = if n > SHOWN { ", the largest" } else { "" };
            format!(", in {n} places{which} inside {}", boxes.iter().map(said).collect::<Vec<_>>().join(" \u{b7} "))
        }
    }
}

/// The box around every differing pixel: x, y, width, height.
pub fn changed_box(a: &RgbImage, b: &RgbImage, level: u8) -> Option<[u32; 4]> {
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
        format!("screen: {:.3}% of pixels differ{}", fraction * 100.0, places(&a.image, &b.image, level))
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
    // In the background's own shade: tesseract picks one threshold for all, and in a low strip a white
    // frame outweighs what is in it.
    let mut shades = [0u32; 256];
    big.pixels().for_each(|p| shades[p[0] as usize] += 1);
    let background = (0..=255u8).max_by_key(|s| shades[*s as usize]).unwrap_or(255);
    let mut padded = GrayImage::from_pixel(big.width() + 2 * OCR_PAD, big.height() + 2 * OCR_PAD, Luma([background]));
    imageops::overlay(&mut padded, &big, OCR_PAD as i64, OCR_PAD as i64);
    static READS: AtomicU32 = AtomicU32::new(0); // several run at once
    let path: PathBuf = runtime().join(format!("ocr-{}-{}.pgm", std::process::id(), READS.fetch_add(1, Ordering::Relaxed)));
    let result = padded.save(&path).map_err(anyhow::Error::from).and_then(|_| {
        run_checked(Command::new("tesseract").arg(&path).arg("-").args(options).env("OMP_THREAD_LIMIT", "1"), Duration::from_secs(60))
    });
    let _ = std::fs::remove_file(&path);
    Ok(String::from_utf8_lossy(&result?.stdout).into_owned())
}

/// On-screen text in reading order. Spacing is kept, so terminal columns and
/// code indentation survive.
pub fn ocr(at: &Where, psm: i64) -> Result<String> {
    read_image(&capture(at)?.0, psm)
}

pub fn read_image(image: &RgbImage, psm: i64) -> Result<String> {
    Ok(tesseract(image, &["--psm", &psm.to_string(), "-c", "preserve_interword_spaces=1"])?.trim_end().to_owned())
}

fn fold(text: &str) -> String {
    // OCR often drops accents: compare without them.
    text.to_lowercase().nfkd().filter(|c| !is_combining_mark(*c)).collect()
}

const OVERLAP: u32 = 32; // rows a band reads past each cut: text up to this tall is whole in one band
const BAND: u32 = 150; // rows per band; below this, starting tesseract costs more than it saves
const MAX_BANDS: u32 = 8; // one tesseract each, all at once

/// The rows each tesseract reads: HEIGHT cut in equal bands, each with its overlap.
fn bands(height: u32) -> Vec<Range<u32>> {
    let n = (height / BAND).clamp(1, MAX_BANDS);
    let cut = |i: u32| (i as u64 * height as u64 / n as u64) as u32;
    (0..n).map(|i| cut(i).saturating_sub(if i > 0 { OVERLAP } else { 0 })..(cut(i + 1) + OVERLAP).min(height)).collect()
}

/// A box in the upscaled capture: left, top, width, height.
type Area = [i64; 4];

/// The words of tesseract's TSV for a band that starts at row TOP.
fn words(tsv: &str, top: u32) -> Vec<(String, Area)> {
    let (dx, dy) = (-(OCR_PAD as i64), top as i64 * OCR_SCALE as i64 - OCR_PAD as i64);
    let mut words = Vec::new();
    for row in tsv.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        if cols.len() == 12 && !cols[11].trim().is_empty() && cols[10].parse::<f64>().is_ok_and(|c| c >= 0.0) {
            let n: Vec<i64> = cols[6..10].iter().filter_map(|v| v.parse().ok()).collect();
            if n.len() == 4 {
                words.push((cols[11].trim().to_owned(), [n[0] + dx, n[1] + dy, n[2], n[3]]));
            }
        }
    }
    words
}

/// Where the WANTED words follow each other, and whether they are whole words there.
fn phrases(words: &[(String, Area)], wanted: &[String]) -> Vec<(Area, bool)> {
    let bare = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_owned();
    let mut matches = Vec::new();
    for i in 0..words.len() {
        let run = &words[i..(i + wanted.len()).min(words.len())];
        if run.len() != wanted.len() || wanted.is_empty() {
            continue;
        }
        // Sparse-text mode puts each word in its own block, so a phrase is words
        // that sit on one baseline, each starting just after the last.
        let on_one_line = run.windows(2).all(|p| {
            let (a, b) = (&p[0].1, &p[1].1);
            let mid = |w: &Area| w[1] as f64 + w[3] as f64 / 2.0;
            let h = a[3].max(b[3]);
            (mid(a) - mid(b)).abs() < h as f64 / 2.0 && (0..2 * h).contains(&(b[0] - (a[0] + a[2])))
        });
        if on_one_line && wanted.iter().zip(run).all(|(want, w)| fold(&w.0).contains(want.as_str())) {
            let left = run.iter().map(|w| w.1[0]).min().unwrap();
            let top = run.iter().map(|w| w.1[1]).min().unwrap();
            let right = run.iter().map(|w| w.1[0] + w.1[2]).max().unwrap();
            let bottom = run.iter().map(|w| w.1[1] + w.1[3]).max().unwrap();
            let word = wanted.iter().zip(run).all(|(want, w)| bare(&fold(&w.0)) == bare(want));
            matches.push(([left, top, right - left, bottom - top], word));
        }
    }
    matches
}

/// Whether a match centred at an upscaled ROW is this band's to report. Near a cut
/// a word may be sliced; the neighbour has it whole. Both keep the rows around the
/// cut itself, as their boxes can differ by a pixel; `add` drops the second.
fn owns(band: &Range<u32>, height: u32, [_, y, _, h]: Area) -> bool {
    let at = |row: u32| row as i64 * OCR_SCALE as i64 * 2;
    let mid = 2 * y + h;
    (band.start == 0 || mid >= at(band.start + OVERLAP / 2)) && (band.end == height || mid < at(band.end - OVERLAP / 2))
}

/// Add a match unless it is one we have, seen by another band or pass.
fn add(found: &mut Vec<(Area, bool)>, (new, word): (Area, bool)) {
    let shared = |a: &Area, i: usize| ((a[i] + a[i + 2]).min(new[i] + new[i + 2]) - a[i].max(new[i])).max(0);
    match found.iter_mut().find(|(a, _)| 2 * shared(a, 0) * shared(a, 1) > (a[2] * a[3]).min(new[2] * new[3])) {
        Some(have) => have.1 |= word,
        None => found.push((new, word)),
    }
}

/// Top to bottom, and left to right on a line.
fn reading_order(found: &mut [(Area, bool)]) {
    let mid = |(a, _): &(Area, bool)| 2 * a[1] + a[3];
    found.sort_by_key(mid);
    let mut rest = found;
    while let Some(first) = rest.first().copied() {
        let line = rest.iter().take_while(|a| mid(a) - mid(&first) <= first.0[3]).count();
        rest[..line].sort_by_key(|(a, _)| a[0]);
        rest = &mut rest[line..];
    }
}

/// Text on the screen: its middle, and whether it is there as whole words, not as a part of one.
#[derive(Clone, Copy)]
pub struct Found {
    pub x: i64,
    pub y: i64,
    pub word: bool,
}

/// TEXT in a capture, found by OCR; empty when not found.
///
/// tesseract is single-threaded here, so the bands are read in parallel. It picks
/// one black/white threshold per image, which in a band can suit the text worse
/// than on the whole screen; the local threshold (Sauvola) finds what that loses.
/// ALL always reads both ways, or a missed second match would look unique. Text
/// too tall for a band needs the frame read WHOLE instead, which is slow.
fn find_in(image: &RgbImage, (ox, oy): (i64, i64), text: &str, all: bool, whole: bool) -> Result<Vec<Found>> {
    let wanted: Vec<String> = fold(text).split_whitespace().map(str::to_owned).collect();
    let (width, height) = image.dimensions();
    let cut = if whole { vec![0..height] } else { bands(height) };
    let plain: &[&str] = &["--psm", "11", "tsv"];
    let passes = [plain, &["--psm", "11", "-c", "thresholding_method=2", "tsv"]];
    let mut found = Vec::new();
    for (i, options) in passes.into_iter().enumerate() {
        let read = |band: &Range<u32>| -> Result<Vec<(Area, bool)>> {
            let strip = imageops::crop_imm(image, 0, band.start, width, band.end - band.start).to_image();
            let mut areas = phrases(&words(&tesseract(&strip, options)?, band.start), &wanted);
            areas.retain(|(a, _)| owns(band, height, *a));
            Ok(areas)
        };
        let read = &read;
        let areas: Vec<Result<Vec<(Area, bool)>>> = std::thread::scope(|s| {
            let threads: Vec<_> = cut.iter().map(|b| s.spawn(move || read(b))).collect();
            threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(anyhow!("OCR thread panicked")))).collect()
        });
        for areas in areas {
            areas?.into_iter().for_each(|a| add(&mut found, a));
        }
        if whole || !found.is_empty() && (i > 0 || !all && found.iter().any(|(_, word)| *word)) {
            break;
        }
    }
    reading_order(&mut found);
    if !all {
        let first = found.iter().position(|(_, word)| *word).unwrap_or(0);
        found = found.into_iter().skip(first).take(1).collect();
    }
    let scale = 2 * OCR_SCALE as i64;
    let middle = |([x, y, w, h], word): (Area, bool)| Found { x: ox + (2 * x + w).div_euclid(scale), y: oy + (2 * y + h).div_euclid(scale), word };
    Ok(found.into_iter().map(middle).collect())
}

/// A blinking caret beside a word can garble it; four shots 0.35 s apart span a
/// whole blink cycle (GTK/Chromium: ~1.2 s). `timeout` keeps trying longer, for
/// content wait-idle can't see coming (network loads).
pub fn find_text(text: &str, window: Option<i64>, all: bool, timeout: f64) -> Result<Vec<Found>> {
    if fold(text).trim().is_empty() {
        return usage("there is no text to look for");
    }
    let deadline = crate::util::monotonic() + timeout;
    let at = window.map(Where::Window).unwrap_or(Where::Screen);
    let mut read: Option<RgbImage> = None;
    let mut read_whole = false;
    for attempt in 0.. {
        let (image, offset) = capture(&at)?;
        // The same pixels read the same again. The slow whole reading waits for a frame
        // that stays, or the last chance: text still to come is found sooner without it.
        let same = read.as_ref() == Some(&image);
        let last = attempt >= 3 && crate::util::monotonic() > deadline;
        let mut found = if same { Vec::new() } else { find_in(&image, offset, text, all, false)? };
        read_whole &= same;
        if found.is_empty() && !read_whole && (same || last) {
            found = find_in(&image, offset, text, all, true)?;
            read_whole = true;
        }
        if !found.is_empty() {
            return Ok(found);
        }
        if last {
            return missing(format!("text {text:?} not found on screen"));
        }
        read = Some(image);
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

    #[test]
    fn changes_apart_get_a_box_each() {
        let (a, mut b) = (RgbImage::new(400, 200), RgbImage::new(400, 200));
        assert_eq!(places(&a, &b, 0), "");
        let mut fill = |x0: u32, y0: u32, w: u32, h: u32| (x0..x0 + w).for_each(|x| (y0..y0 + h).for_each(|y| b.put_pixel(x, y, Rgb([9, 9, 9]))));
        fill(300, 10, 40, 5);
        fill(5, 150, 60, 30); // over several tiles
        assert_eq!(changed_boxes(&a, &b, 0), [[300, 10, 40, 5], [5, 150, 60, 30]]);
        assert_eq!(places(&a, &b, 0), ", in 2 places inside 300 10 40 5 \u{b7} 5 150 60 30");
        assert_eq!(places(&a, &b, 9), "", "below the level");
    }

    #[test]
    fn a_whole_word_is_told_from_a_part() {
        let word = |t: &str, x: i64| (t.to_owned(), [x, 0, 40, 20]);
        let found = phrases(&[word("BOOK", 0), word("OK.", 100), word("Look", 200)], &["ok".into()]);
        assert_eq!(found.iter().map(|(a, word)| (a[0], *word)).collect::<Vec<_>>(), [(0, false), (100, true), (200, false)]);
    }

    #[test]
    fn bands_cover_the_screen_and_report_a_word_once() {
        assert_eq!(bands(200), [0..200], "too low to cut");
        for height in [300, 1080, 1200, 2160] {
            let cut = bands(height);
            assert!(cut.len() > 1 && cut.len() <= MAX_BANDS as usize && cut[0].start == 0 && cut.last().unwrap().end == height);
            // Text no taller than the overlap: wherever it is, a band that has all of it reports it.
            let tall = OVERLAP as i64 * OCR_SCALE as i64;
            for y in 0..=height as i64 * OCR_SCALE as i64 - tall {
                let word = [10, y, 90, tall];
                let whole = |b: &Range<u32>| y >= b.start as i64 * OCR_SCALE as i64 && y + tall <= b.end as i64 * OCR_SCALE as i64;
                let owners: Vec<_> = cut.iter().filter(|b| owns(b, height, word)).collect();
                assert!(!owners.is_empty() && owners.into_iter().all(whole), "{height}: {y}");
            }
        }
    }

    #[test]
    fn matches_merge_in_reading_order() {
        let mut found = Vec::new();
        for area in [[500, 101, 80, 20], [20, 300, 80, 20], [20, 100, 80, 24], [499, 100, 80, 21], [585, 100, 80, 20]] {
            add(&mut found, (area, area[0] == 499));
        }
        assert_eq!(found.len(), 4, "one word seen by two bands: {found:?}");
        reading_order(&mut found);
        assert!(found[1].1, "a whole word to one band is one");
        let found: Vec<Area> = found.into_iter().map(|(a, _)| a).collect();
        assert_eq!(found, [[20, 100, 80, 24], [500, 101, 80, 20], [585, 100, 80, 20], [20, 300, 80, 20]]);
    }
}
