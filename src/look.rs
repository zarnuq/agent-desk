//! `look`: what an action did, in one call. It reads the live frame stream the pane
//! uses, so it returns as soon as the screen settles instead of after a fixed wait,
//! and shows only what changed since the last look.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{imageops, RgbImage};

use crate::pane::rfb;
use crate::util::*;
use crate::vision::changed_box;

/// Still for this long is settled.
const QUIET: f64 = 0.12;
/// How long an app gets to react to the last input. A change already there may be an
/// earlier action's; only one seen arriving ends this wait sooner.
const REACTION: f64 = 0.4;
/// How long a window may stay black after it opened: an app maps it before it draws.
const FIRST_DRAWING: f64 = 2.0;
/// Changes no bigger than this (a caret, a spinner) don't keep the screen from settling.
const SMALL: usize = 64 * 64;
const LEVEL: u8 = 0; // frames are lossless, and a dark theme's highlight is a few levels
const MARGIN: u32 = 24;
pub const MEMORY: &str = "look.ppm";

pub struct Look {
    /// What to show, or None: nothing changed since the last look.
    pub image: Option<RgbImage>,
    /// The whole screen, for `remember`.
    pub frame: RgbImage,
    /// Where on the screen the image's top left corner is.
    pub origin: (u32, u32),
    pub whole: bool,
    pub settled: bool,
    pub took: f64,
}

/// The frames of `view.vnc`, for as long as it lives.
struct Stream {
    shared: Arc<rfb::Shared>,
    updates: mpsc::Receiver<()>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared.quit();
    }
}

/// The screen from before a step until it has settled after it.
pub struct Settling(Stream);

impl Settling {
    pub fn begin(root: &Path) -> Result<Self> {
        Ok(Self(Stream::open(root, monotonic() + 1.0)?))
    }

    /// Call it right after the step. Without a change, as long as an app may take to react.
    pub fn end(self) -> Result<bool> {
        let now = monotonic();
        self.0.settle(now + REACTION, 0.0, now + 2.0)
    }
}

impl Stream {
    /// Connected, with the screen as it is now. The first frame WayVNC sends is blank or what its
    /// last viewer got, and the current one follows at once; taken for a change, it would look as
    /// though the app had reacted.
    fn open(root: &Path, until: f64) -> Result<Self> {
        let (tx, updates) = mpsc::channel();
        let shared = rfb::Shared::new();
        rfb::spawn(root.join("view.vnc"), shared.clone(), move || {
            let _ = tx.send(()); // the look may be over
        });
        let stream = Self { shared, updates };
        loop {
            {
                let frame = stream.shared.frame.lock().unwrap();
                if frame.updates > 0 {
                    break;
                }
                if let Some(e) = &frame.error {
                    bail!("the frame stream failed: {e}");
                }
            }
            if !stream.wait(until)? {
                bail!("no frame from the agent desktop");
            }
        }
        stream.wait(monotonic() + 0.05)?;
        stream.moved();
        Ok(stream)
    }

    /// True on an update, false once it is `until`.
    fn wait(&self, until: f64) -> Result<bool> {
        match self.updates.recv_timeout(Duration::from_secs_f64((until - monotonic()).max(0.0))) {
            Ok(()) => Ok(true),
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => Err(anyhow!("the frame stream ended")),
        }
    }

    /// Nothing but black, the pointer aside.
    fn blank(&self) -> bool {
        self.shared.frame.lock().unwrap().pixels.iter().filter(|p| (p.r(), p.g(), p.b()) != (0, 0, 0)).nth(24 * 24).is_none()
    }

    fn image(&self) -> Result<RgbImage> {
        let mut frame = self.shared.frame.lock().unwrap();
        frame.area = 0;
        let bytes: Vec<u8> = frame.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
        RgbImage::from_raw(frame.width as u32, frame.height as u32, bytes).ok_or_else(|| anyhow!("bad frame"))
    }

    /// Wait until nothing moves any more, but not past `until`. An app gets until `react_by` to begin,
    /// and one with a window until `draws_by` to show more than black. Did it settle?
    fn settle(&self, react_by: f64, draws_by: f64, until: f64) -> Result<bool> {
        let mut reacted = self.moved();
        let mut last_change = monotonic();
        loop {
            let mut still = if reacted { last_change + QUIET } else { react_by.max(last_change + QUIET) };
            if still < draws_by && self.blank() {
                still = draws_by;
            }
            if !self.wait(still.min(until))? {
                return Ok(still <= until);
            }
            if self.moved() {
                reacted = true;
                last_change = monotonic();
            }
        }
    }

    /// Did more than a caret change since this was last asked?
    fn moved(&self) -> bool {
        std::mem::take(&mut self.shared.frame.lock().unwrap().area) > SMALL
    }
}

/// The part to show for a change: with some context, or None when the whole screen is
/// hardly more.
fn crop([x, y, w, h]: [u32; 4], width: u32, height: u32) -> Option<[u32; 4]> {
    let (x0, y0) = (x.saturating_sub(MARGIN), y.saturating_sub(MARGIN));
    let (x1, y1) = ((x + w + MARGIN).min(width), (y + h + MARGIN).min(height));
    let part = [x0, y0, x1 - x0, y1 - y0];
    ((part[2] as u64 * part[3] as u64) * 2 < width as u64 * height as u64).then_some(part)
}

/// Wait for the screen to settle and compare it with the last look (`whole`: show all
/// of it regardless). `since_input`: seconds since anything was done to the desktop;
/// `windows`: is one open, so that a black screen can't be all there is?
pub fn look(root: &Path, whole: bool, timeout: f64, since_input: f64, windows: bool) -> Result<Look> {
    let start = monotonic();
    let until = start + timeout;
    let before = image::open(root.join(MEMORY)).ok().map(|i| i.to_rgb8());
    let stream = Stream::open(root, start + timeout.max(3.0))?;
    let changed = |now: &RgbImage| match &before {
        Some(b) if b.dimensions() == now.dimensions() => changed_box(b, now, LEVEL),
        _ => Some([0, 0, now.width(), now.height()]),
    };
    let known_black = before.as_ref().is_some_and(|b| b.pixels().filter(|p| p.0 != [0, 0, 0]).nth(24 * 24).is_none());
    let draws_by = if windows && !known_black { start + FIRST_DRAWING } else { 0.0 };
    let settled = stream.settle(start + REACTION - since_input, draws_by, until)?;
    let now = stream.image()?;
    let change = changed(&now);
    let (w, h) = now.dimensions();
    let part = if whole { None } else { change.and_then(|c| crop(c, w, h)) };
    let image = match (part, change) {
        (Some([x, y, w, h]), _) => Some(imageops::crop_imm(&now, x, y, w, h).to_image()),
        (None, None) if !whole => None,
        _ => Some(now.clone()),
    };
    let origin = part.map_or((0, 0), |[x, y, ..]| (x, y));
    Ok(Look { image, frame: now, origin, whole: part.is_none(), settled, took: monotonic() - start })
}

/// Did the spot about to be clicked change since the last look? A person, a late dialog
/// or a page still loading can move things between seeing and clicking.
pub fn moved_since(root: &Path, x: i64, y: i64) -> Result<bool> {
    const HALF: i64 = 24;
    let Ok(before) = image::open(root.join(MEMORY)).map(|i| i.to_rgb8()) else { return Ok(false) };
    let stream = Stream::open(root, monotonic() + 3.0)?;
    let now = stream.image()?;
    if before.dimensions() != now.dimensions() {
        return Ok(true);
    }
    let spot = |max: u32, v: i64| (v - HALF).clamp(0, max as i64) as u32..(v + HALF).clamp(0, max as i64) as u32;
    let (mut all, mut differ) = (0, 0);
    for py in spot(now.height(), y) {
        for px in spot(now.width(), x) {
            all += 1;
            differ += (before.get_pixel(px, py) != now.get_pixel(px, py)) as u32;
        }
    }
    Ok(differ * 10 > all) // a caret blinking there is less
}

/// The next look compares with this one. Called once its result has been delivered:
/// a change nobody was shown must be shown next time.
pub fn remember(root: &Path, frame: &RgbImage) -> Result<()> {
    let temp = root.join(format!("look-{}.ppm", std::process::id()));
    let saved = frame.save(&temp).map_err(anyhow::Error::from).and_then(|()| Ok(fs::rename(&temp, root.join(MEMORY))?));
    if saved.is_err() {
        let _ = fs::remove_file(&temp);
    }
    saved
}

/// As the kind its name asks for; PNG for reading back at once: fast over small.
pub fn save(image: &RgbImage, scale: f64, path: &PathBuf) -> Result<(u32, u32)> {
    let size = |v: u32| ((v as f64 * scale).round() as u32).max(1);
    let scaled;
    let image = if scale == 1.0 {
        image
    } else {
        scaled = imageops::resize(image, size(image.width()), size(image.height()), imageops::FilterType::Triangle);
        &scaled
    };
    if path.extension().is_some_and(|e| !e.eq_ignore_ascii_case("png")) {
        image.save(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        return Ok(image.dimensions());
    }
    let file = BufWriter::new(fs::File::create(path).map_err(|e| anyhow!("{}: {e}", path.display()))?);
    image.write_with_encoder(PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::Sub))?;
    Ok(image.dimensions())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_keep_context_and_stay_on_screen() {
        assert_eq!(crop([100, 100, 50, 20], 1920, 1200), Some([76, 76, 98, 68]));
        assert_eq!(crop([0, 0, 10, 10], 1920, 1200), Some([0, 0, 34, 34]));
        assert_eq!(crop([1900, 1190, 20, 10], 1920, 1200), Some([1876, 1166, 44, 34]));
        assert_eq!(crop([0, 0, 1920, 700], 1920, 1200), None, "most of the screen: show all of it");
    }
}
