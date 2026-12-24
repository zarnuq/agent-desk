//! App icons for the Apps menu: the freedesktop lookup (the user's GTK icon
//! theme, the themes it inherits, hicolor, then pixmaps), PNG or SVG,
//! rendered to a small RGBA square.

use std::fs;
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// Icon base dirs in lookup order: $XDG_DATA_HOME/icons, ~/.icons, $XDG_DATA_DIRS/*/icons.
fn bases() -> Vec<PathBuf> {
    let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/share"));
    let data_dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut out = vec![data_home.join("icons"), home().join(".icons")];
    out.extend(data_dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("icons")));
    out
}

/// The GTK icon theme (gtk-4.0, then gtk-3.0 settings.ini), as GTK apps see it.
fn user_theme() -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    ["gtk-4.0", "gtk-3.0"].iter().find_map(|d| {
        let text = fs::read_to_string(config.join(d).join("settings.ini")).ok()?;
        text.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "gtk-icon-theme-name").then(|| v.trim().trim_matches('"').to_owned()).filter(|v| !v.is_empty())
        })
    })
}

/// A theme, then its Inherits= chain, then hicolor; each once.
pub fn theme_chain() -> Vec<String> {
    let mut chain: Vec<String> = Vec::new();
    let mut queue: Vec<String> = user_theme().into_iter().collect();
    while let Some(theme) = queue.pop() {
        if chain.contains(&theme) || chain.len() > 8 {
            continue;
        }
        let inherits = bases().iter().find_map(|b| fs::read_to_string(b.join(&theme).join("index.theme")).ok()).and_then(|t| {
            t.lines().find_map(|l| l.strip_prefix("Inherits=").map(|v| v.split(',').map(|s| s.trim().to_owned()).collect::<Vec<_>>()))
        });
        chain.push(theme);
        for parent in inherits.unwrap_or_default().into_iter().rev() {
            queue.push(parent);
        }
    }
    if !chain.iter().any(|t| t == "hicolor") {
        chain.push("hicolor".into());
    }
    chain
}

const SIZES: [&str; 10] = ["48x48", "64x64", "scalable", "32x32", "128x128", "256x256", "24x24", "22x22", "512x512", "16x16"];

/// The file for an Icon= value: an absolute path as is, else the first hit in
/// the theme chain (both size/apps and apps/size layouts), else pixmaps.
pub fn find(icon: &str, themes: &[String]) -> Option<PathBuf> {
    if icon.is_empty() {
        return None;
    }
    if icon.starts_with('/') {
        return Path::new(icon).is_file().then(|| PathBuf::from(icon));
    }
    let bases = bases();
    for theme in themes {
        for base in &bases {
            let dir = base.join(theme);
            if !dir.is_dir() {
                continue;
            }
            for size in SIZES {
                let short = size.split('x').next().unwrap_or(size);
                for sub in [format!("{size}/apps"), format!("apps/{short}"), format!("apps/{size}")] {
                    for ext in ["png", "svg"] {
                        let path = dir.join(&sub).join(format!("{icon}.{ext}"));
                        if path.is_file() {
                            return Some(path);
                        }
                    }
                }
            }
        }
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_dirs.split(':').flat_map(|d| ["png", "svg"].map(|ext| Path::new(d).join("pixmaps").join(format!("{icon}.{ext}")))).find(|p| p.is_file())
}

/// `px`×`px` straight RGBA, the icon fitted and centred.
pub fn render(path: &Path, px: u32) -> Option<Vec<u8>> {
    let data = fs::read(path).ok()?;
    let mut canvas = resvg::tiny_skia::Pixmap::new(px, px)?;
    if path.extension().is_some_and(|e| e == "svg") {
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default(), &resvg::usvg::Resolvers::default()).ok()?;
        let size = tree.size();
        let scale = px as f32 / size.width().max(size.height());
        let dx = (px as f32 - size.width() * scale) / 2.0;
        let dy = (px as f32 - size.height() * scale) / 2.0;
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy), &mut canvas.as_mut());
        // tiny-skia is premultiplied; egui's from_rgba_unmultiplied wants straight alpha
        return Some(canvas.pixels().iter().flat_map(|p| { let c = p.demultiply(); [c.red(), c.green(), c.blue(), c.alpha()] }).collect());
    }
    let img = image::load_from_memory(&data).ok()?.into_rgba8();
    let img = image::imageops::resize(&img, px, px, image::imageops::FilterType::Triangle);
    Some(img.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_svg_and_png() {
        let dir = std::env::temp_dir().join(format!("agent-desk-icons-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("a.svg");
        fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##).unwrap();
        let px = render(&svg, 8).unwrap();
        assert_eq!(px.len(), 8 * 8 * 4);
        assert_eq!(&px[..4], &[255, 0, 0, 255]);
        let png = dir.join("b.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255])).save(&png).unwrap();
        assert_eq!(&render(&png, 8).unwrap()[..4], &[0, 0, 255, 255]);
        assert!(find(&svg.display().to_string(), &[]).is_some() && find("", &[]).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
