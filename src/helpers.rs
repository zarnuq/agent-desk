//! Python helpers embedded in the binary: the Marionette browser client and the
//! AT-SPI reader (AT-SPI goes through gi, which is native there). Written to the
//! private runtime dir on use, so the install is one file wherever it lives.

use std::fs;
use std::path::PathBuf;

use anyhow::{bail, Result};

use crate::util::{private_dir, runtime};

const FILES: [(&str, &str); 2] = [
    ("browser.py", include_str!("../helpers/browser.py")),
    ("a11y.py", include_str!("../helpers/a11y.py")),
];

pub fn path(name: &str) -> Result<PathBuf> {
    let Some((_, text)) = FILES.iter().find(|(n, _)| *n == name) else { bail!("no helper {name}") };
    let dir = runtime().join("helpers");
    private_dir(&runtime())?;
    private_dir(&dir)?;
    let file = dir.join(name);
    if fs::read_to_string(&file).ok().as_deref() != Some(*text) {
        let temp = dir.join(format!("{name}.tmp"));
        fs::write(&temp, text)?;
        fs::rename(&temp, &file)?;
    }
    Ok(file)
}
