//! Saves and loads settings, the tab list and each tab's history under
//! ~/Library/Application Support/dterm.

use std::fs;
use std::path::PathBuf;

#[derive(Clone, PartialEq)]
pub struct Settings {
    pub tabs_left: bool,
    /// How solid the glass colour is, 0 to 1.
    pub tint: f64,
    /// Strength of the background blur, 0 to 1.
    pub blur: f64,
    pub light: bool,
    pub font_size: f64,
    pub copy_on_select: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { tabs_left: false, tint: 0.85, blur: 0.5, light: false, font_size: 13.0, copy_on_select: false }
    }
}

pub struct SavedTab {
    pub id: u64,
    pub name: String,
    pub cwd: String,
}

#[derive(Default)]
pub struct Saved {
    pub settings: Settings,
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    pub frame: Option<[f64; 4]>,
}

pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("DTERM_HOME") {
        return PathBuf::from(d);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join("Library/Application Support/dterm")
}

/// One of a tab's files: its history, reload snapshot or startup command.
fn tab_file(id: u64, kind: &str) -> PathBuf {
    dir().join(format!("tab-{id}.{kind}"))
}

/// Reads and removes a tab's file.
fn take(id: u64, kind: &str) -> Vec<u8> {
    let data = fs::read(tab_file(id, kind)).unwrap_or_default();
    let _ = fs::remove_file(tab_file(id, kind));
    data
}

fn write_atomic(path: &PathBuf, data: &[u8]) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, data).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

pub fn load() -> Saved {
    let mut saved = Saved::default();
    let Ok(text) = fs::read_to_string(dir().join("state.txt")) else { return saved };
    let s = &mut saved.settings;
    for line in text.lines() {
        let Some((key, val)) = line.split_once('=') else { continue };
        match key {
            "tabs" => s.tabs_left = val == "left",
            "glass" => s.tint = val.parse().unwrap_or(s.tint).clamp(0.0, 1.0),
            "blur" => s.blur = val.parse().unwrap_or(s.blur).clamp(0.0, 1.0),
            "shade" => s.light = val == "light",
            "font" => s.font_size = val.parse().unwrap_or(s.font_size).clamp(8.0, 32.0),
            "copy_on_select" => s.copy_on_select = val == "1",
            "active" => saved.active = val.parse().unwrap_or(0),
            "frame" => {
                let v: Vec<f64> = val.split(',').filter_map(|n| n.parse().ok()).collect();
                if let [x, y, w, h] = v[..] {
                    saved.frame = Some([x, y, w, h]);
                }
            }
            "tab" => {
                let mut parts = val.splitn(3, '\t');
                if let (Some(id), Some(name), Some(cwd)) = (parts.next(), parts.next(), parts.next()) {
                    if let Ok(id) = id.parse() {
                        saved.tabs.push(SavedTab { id, name: name.into(), cwd: cwd.into() });
                    }
                }
            }
            _ => {}
        }
    }
    saved
}

pub fn save(saved: &Saved) {
    let _ = fs::create_dir_all(dir());
    let s = &saved.settings;
    let mut text = format!(
        "tabs={}\nglass={:.3}\nblur={:.3}\nshade={}\nfont={}\ncopy_on_select={}\nactive={}\n",
        if s.tabs_left { "left" } else { "top" },
        s.tint,
        s.blur,
        if s.light { "light" } else { "dark" },
        s.font_size,
        s.copy_on_select as u8,
        saved.active,
    );
    if let Some([x, y, w, h]) = saved.frame {
        text.push_str(&format!("frame={x},{y},{w},{h}\n"));
    }
    for tab in &saved.tabs {
        let name: String = tab.name.chars().filter(|c| !c.is_control()).collect();
        text.push_str(&format!("tab={}\t{}\t{}\n", tab.id, name, tab.cwd));
    }
    write_atomic(&dir().join("state.txt"), text.as_bytes());
}

pub fn load_history(id: u64) -> Vec<u8> {
    fs::read(tab_file(id, "history")).unwrap_or_default()
}

pub fn save_history(id: u64, data: &[u8]) {
    let _ = fs::create_dir_all(dir());
    write_atomic(&tab_file(id, "history"), data);
}

/// Saves a tab's terminal for the copy of dterm that is taking over.
pub fn save_snapshot(id: u64, data: &[u8]) {
    let _ = fs::create_dir_all(dir());
    write_atomic(&tab_file(id, "reload"), data);
}

pub fn take_snapshot(id: u64) -> Vec<u8> {
    take(id, "reload")
}

pub fn has_snapshot(id: u64) -> bool {
    tab_file(id, "reload").exists()
}

/// Reads and removes the command a restored tab should run once, kept in
/// `tab-<id>.run`.
pub fn take_command(id: u64) -> Option<String> {
    let text = String::from_utf8(take(id, "run")).ok()?;
    text.lines().next().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string)
}

/// Forgets the folders programs last reported, so each reports again. A
/// program that only reports changes keeps its last one in
/// `/tmp/dterm-cwd-<pid>`.
pub fn forget_reported_folders() {
    for entry in fs::read_dir("/tmp").into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with("dterm-cwd-") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Removes history files that belong to no open tab.
pub fn prune_history(keep: &[u64]) {
    let Ok(entries) = fs::read_dir(dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let id = name.strip_prefix("tab-").and_then(|n| n.strip_suffix(".history")).and_then(|n| n.parse().ok());
        if let Some(id) = id {
            if !keep.contains(&id) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}
