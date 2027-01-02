//! What Folio remembers between uses: where each PDF was left.
//! It is a small text file in the user's local app data, and never leaves this computer.
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub page: usize,
    /// How far down the page, in page points.
    pub top: f32,
    /// None if the page is fitted to the window.
    pub zoom: Option<f32>,
}

const MOST: usize = 300;

pub fn folder() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("folio-test-{}-store", std::process::id()));
    }
    std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from).join(crate::ID)
}

pub fn key(p: &Path) -> String {
    let full = std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
    full.to_string_lossy().to_lowercase()
}

/// Each PDF by its path in small letters, with the place and the path as it is written on the disk.
fn read(dir: &Path) -> Vec<(String, Place, String)> {
    let text = std::fs::read_to_string(dir.join("places.txt")).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut v = l.split('\t');
            let (page, top, zoom) = (v.next()?.parse().ok()?, v.next()?.parse().ok()?, v.next()?.parse::<f32>().ok()?);
            let k = v.next()?.to_string();
            // Folio 0.4.1 and older did not keep the last part.
            let real = v.next().unwrap_or(&k).to_string();
            Some((k, Place { page, top, zoom: (zoom > 0.0).then_some(zoom) }, real))
        })
        .collect()
}

/// Other windows may write at the same time, so the file is swapped in whole.
fn swap(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join(name)).inspect_err(|_| _ = std::fs::remove_file(&tmp))
}

pub fn place(dir: &Path, p: &Path) -> Option<Place> {
    let k = key(p);
    read(dir).into_iter().find(|e| e.0 == k).map(|e| e.1)
}

pub fn keep(dir: &Path, p: &Path, at: Place) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let k = key(p);
    let mut all = read(dir);
    all.retain(|e| e.0 != k);
    all.insert(0, (k, at, std::path::absolute(p).unwrap_or_else(|_| p.to_owned()).to_string_lossy().into_owned()));
    all.truncate(MOST);
    let text: String = all.iter().map(|(k, a, real)| format!("{}\t{:.1}\t{:.3}\t{k}\t{real}\n", a.page, a.top, a.zoom.unwrap_or(0.0))).collect();
    let _ = swap(dir, "places.txt", &text);
}

/// The PDFs read last that are still there, newest first.
pub fn recent(dir: &Path, most: usize) -> Vec<PathBuf> {
    read(dir).into_iter().map(|e| PathBuf::from(e.2)).filter(|p| p.is_file()).take(most).collect()
}

/// Remembering is on unless it was turned off.
pub fn remembers(dir: &Path) -> bool {
    !dir.join("forget").exists()
}

pub fn set_remember(dir: &Path, on: bool) {
    if on {
        let _ = std::fs::remove_file(dir.join("forget"));
    } else {
        clear(dir);
        let _ = swap(dir, "forget", "Folio does not remember where PDFs were left.\n");
    }
}

/// PDFs opened from a folder go to a tab of the open window, unless that was turned off.
pub fn tabs(dir: &Path) -> bool {
    !dir.join("windows").exists()
}

pub fn set_tabs(dir: &Path, on: bool) {
    if on {
        let _ = std::fs::remove_file(dir.join("windows"));
    } else {
        let _ = swap(dir, "windows", "Folio opens each PDF in a window of its own.\n");
    }
}

/// Delete remembered places and leftovers of updates. Returns how many places there were.
pub fn clear(dir: &Path) -> usize {
    let n = read(dir).len();
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name == "places.txt" || name.ends_with(".tmp") || name.starts_with("update-") {
            let _ = std::fs::remove_file(f.path());
        }
    }
    n
}
