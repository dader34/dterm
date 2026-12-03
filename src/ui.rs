//! Everything the window shows and reacts to: tabs, the terminal grid,
//! selection, the settings panel, and keyboard and mouse handling.

use objc2::rc::Retained;
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSDictionary, NSRect, NSString, NSURL};

use crate::gfx::{self, contains, fill, gradient, outline, rect, Face, Fonts, Rgba};
use crate::pty::{self, Pty};
use crate::store::{self, Saved, SavedTab, Settings};
use crate::term::{self, Color, Term};

const BAR: f64 = 32.0;
const SIDE: f64 = 176.0;
const ROW: f64 = 30.0;
/// Height of the drag strip above the terminal when tabs are on the left.
const STRIP: f64 = 22.0;
const PAD: f64 = 10.0;
const HISTORY_LINES: usize = 3000;
/// Ticks (10 ms each) a resize must pause before shells are told.
const RESIZE_PAUSE: u64 = 12;
/// Longest a program may hold back redraws, in ticks.
const SYNC_LIMIT: u32 = 20;
/// Ticks without output after which a tab counts as finished printing.
const QUIET: u32 = 100;
/// Shortest run of output, in ticks, worth flagging when it ends unwatched.
const NOTABLE: u32 = 300;
/// Ticks the folder text reads "Copied" after a click.
const FLASH: u64 = 100;
/// Longest a reload waits for programs to finish what they are printing, in ticks.
const RELOAD_WAIT: u32 = 50;
/// Longest the new copy may take to pick up the tabs.
const RELOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Environment variable listing the shells passed to a new copy of dterm.
const HANDOFF: &str = "DTERM_HANDOFF";
const VSCODE: &str = "com.microsoft.VSCode";
const WHITE: (f64, f64, f64) = (1.0, 1.0, 1.0);

/// A running shell passed on by the copy of dterm this one replaces.
struct Handoff {
    id: u64,
    fd: i32,
    pid: i32,
    cols: usize,
    rows: usize,
}

/// Reads the list of passed-on shells and clears it so shells don't inherit it.
fn take_handoff() -> Vec<Handoff> {
    let list = std::env::var(HANDOFF).unwrap_or_default();
    // Called once at startup, before any other thread reads the environment.
    unsafe { std::env::remove_var(HANDOFF) };
    list.split(',')
        .filter_map(|entry| {
            let mut n = entry.split(':');
            Some(Handoff {
                id: n.next()?.parse().ok()?,
                fd: n.next()?.parse().ok()?,
                pid: n.next()?.parse().ok()?,
                cols: n.next()?.parse().ok()?,
                rows: n.next()?.parse().ok()?,
            })
        })
        .collect()
}

/// Escapes a path the way a shell expects it typed.
fn shell_escape(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if !(c.is_alphanumeric() || "/._-+,:@%=".contains(c)) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Paths of the files on the clipboard, as copied in Finder.
fn copied_files(board: &NSPasteboard) -> Option<String> {
    let mut paths = Vec::new();
    for item in board.pasteboardItems()?.iter() {
        let url = unsafe { item.stringForType(NSPasteboardTypeFileURL) };
        if let Some(path) = url.and_then(|u| NSURL::URLWithString(&u)).and_then(|u| u.path()) {
            paths.push(shell_escape(&path.to_string()));
        }
    }
    if paths.is_empty() { None } else { Some(paths.join(" ")) }
}

/// Saves a picture on the clipboard as a PNG file and returns its path, so
/// programs that take pictures by path (such as Claude) can attach it.
fn copied_picture(board: &NSPasteboard) -> Option<String> {
    let png = unsafe { board.dataForType(NSPasteboardTypePNG) }.or_else(|| {
        let tiff = unsafe { board.dataForType(NSPasteboardTypeTIFF) }?;
        let image = NSBitmapImageRep::imageRepWithData(&tiff)?;
        unsafe { image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }
    })?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = std::env::temp_dir().join(format!("dterm-paste-{stamp}.png"));
    let path = path.to_str()?;
    png.writeToFile_atomically(&NSString::from_str(path), true).then(|| shell_escape(path))
}

fn set_clipboard(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    unsafe { board.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) };
}

/// Hands arguments to the macOS `open` command.
fn open(args: &[&str]) {
    let _ = std::process::Command::new("/usr/bin/open").args(args).spawn();
}

/// The full form of a path written in terminal text, if it exists on disk.
/// Relative paths are read against `cwd`.
fn existing_path(text: &str, cwd: &str) -> Option<String> {
    use std::path::Path;
    let path = if text == "~" {
        Path::new(&home()).to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        Path::new(&home()).join(rest)
    } else if text.contains('/') && text != "/" {
        Path::new(cwd).join(text)
    } else {
        return None;
    };
    path.exists().then(|| path.to_str().map(String::from))?
}

/// Opens a web address in the browser, or shows a file or folder in Finder.
fn open_link(link: &str) {
    if link.starts_with('/') && !std::path::Path::new(link).is_dir() {
        open(&["-R", link]);
    } else {
        open(&[link]);
    }
}

/// A path with the home folder written as ~.
fn tilde(path: &str) -> String {
    match path.strip_prefix(&home()) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// Whether a typed character is text rather than a control or function key.
fn is_text(c: &char) -> bool {
    !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(c)
}

/// Applies a key press to a line of text being typed.
fn type_into(text: &mut String, code: u16, chars: &str) {
    if code == 51 {
        text.pop();
    } else {
        text.extend(chars.chars().filter(is_text));
    }
}

fn a(c: (f64, f64, f64), alpha: f64) -> Rgba {
    (c.0, c.1, c.2, alpha)
}

fn rgb8(c: (u8, u8, u8), alpha: f64) -> Rgba {
    (c.0 as f64 / 255.0, c.1 as f64 / 255.0, c.2 as f64 / 255.0, alpha)
}

struct Theme {
    base: (f64, f64, f64),
    ink: (f64, f64, f64),
    accent: (f64, f64, f64),
    accent2: (f64, f64, f64),
    fg: (u8, u8, u8),
    bg: (u8, u8, u8),
    ansi: [(u8, u8, u8); 16],
}

const DARK: Theme = Theme {
    base: (0.03, 0.11, 0.17),
    ink: (0.93, 0.98, 1.0),
    accent: (0.30, 0.80, 1.0),
    accent2: (0.50, 0.92, 0.62),
    fg: (232, 246, 255),
    bg: (8, 28, 44),
    ansi: [
        (20, 40, 56),
        (255, 107, 129),
        (124, 232, 128),
        (255, 221, 102),
        (92, 172, 255),
        (214, 146, 255),
        (90, 230, 240),
        (220, 238, 248),
        (106, 140, 160),
        (255, 150, 165),
        (170, 250, 160),
        (255, 236, 150),
        (140, 200, 255),
        (230, 180, 255),
        (150, 244, 250),
        (255, 255, 255),
    ],
};

const LIGHT: Theme = Theme {
    base: (0.90, 0.96, 1.0),
    ink: (0.03, 0.20, 0.30),
    accent: (0.0, 0.55, 0.90),
    accent2: (0.15, 0.72, 0.45),
    fg: (8, 44, 66),
    bg: (230, 245, 255),
    ansi: [
        (10, 40, 60),
        (200, 30, 60),
        (20, 140, 60),
        (170, 110, 0),
        (0, 100, 210),
        (150, 50, 190),
        (0, 140, 160),
        (90, 120, 140),
        (60, 90, 110),
        (225, 60, 85),
        (40, 165, 80),
        (195, 135, 0),
        (30, 125, 235),
        (175, 80, 215),
        (0, 165, 185),
        (30, 60, 80),
    ],
};

/// What the window should do after an event; done once the state is released.
#[derive(PartialEq)]
pub enum Action {
    None,
    DragWindow,
    Quit,
    Minimize,
    Zoom,
    Hide,
    Menu,
    Apply,
    Reload,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Chrome,
    Close,
    Min,
    Zoom,
    Tab(usize),
    TabClose(usize),
    NewTab,
    Gear,
    Folder,
    Code,
    Path,
    Backdrop,
    Panel,
    TabsTop,
    TabsLeft,
    Dark,
    Light,
    Tint,
    Blur,
    FontMinus,
    FontPlus,
    CopySel,
}

#[derive(PartialEq)]
enum Drag {
    None,
    Select,
    Slider(Hit),
    Tab(usize),
    Report(u8),
}

/// A selection. Lines are counted from the first line the tab ever printed.
#[derive(Clone, Copy)]
struct Sel {
    anchor: (usize, usize),
    head: (usize, usize),
    /// The word or line first clicked, when selecting by word or line.
    origin: Option<((usize, usize), (usize, usize))>,
    by_line: bool,
}

impl Sel {
    fn span(anchor: (usize, usize), head: (usize, usize)) -> Sel {
        Sel { anchor, head, origin: None, by_line: false }
    }

    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

struct Tab {
    id: u64,
    term: Term,
    pty: Option<Pty>,
    /// Name typed by the user; empty means name the tab automatically.
    name: String,
    auto_name: String,
    cwd: String,
    sel: Option<Sel>,
    scroll_acc: f64,
    history_dirty: bool,
    /// Ticks spent waiting for a program to finish a redraw.
    sync_wait: u32,
    /// When the program in the foreground started, in seconds since 1970.
    running_since: Option<u64>,
    /// Command to type once the new shell has shown its prompt.
    startup: Option<String>,
    /// Ticks since the tab last printed; None until it first does.
    idle: Option<u32>,
    /// Ticks the current run of output has lasted.
    burst: u32,
    /// Finished printing while nobody was looking.
    unseen: bool,
}

impl Tab {
    fn saved(&self) -> SavedTab {
        SavedTab { id: self.id, name: self.name.clone(), cwd: self.cwd.clone() }
    }

    fn busy(&self) -> bool {
        self.idle.is_some_and(|idle| idle < QUIET)
    }

    fn title(&self) -> &str {
        if !self.name.is_empty() {
            &self.name
        } else if !self.term.title.is_empty() {
            &self.term.title
        } else {
            &self.auto_name
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        if let Some(pty) = self.pty.as_mut() {
            pty.write(bytes);
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub opt: bool,
    pub cmd: bool,
}

pub struct App {
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    pub settings: Settings,
    fonts: Fonts,
    hits: Vec<(NSRect, Hit)>,
    hover: Option<Hit>,
    settings_open: bool,
    rename: Option<(usize, String)>,
    drag: Drag,
    size: (f64, f64),
    frame: Option<[f64; 4]>,
    focused: bool,
    dirty: bool,
    state_dirty: bool,
    ticks: u64,
    last_cell: (usize, usize),
    mouse: (f64, f64),
    /// Tick at which a window resize is passed on to the shells.
    resize_at: Option<u64>,
    /// Cells of the link under the pointer while Command is held.
    link: Vec<(usize, usize)>,
    /// The second the timer last showed.
    timer_shown: u64,
    /// Tick until which the folder text reads "Copied".
    flash_until: u64,
    /// Text being searched for while the find field is open.
    find: Option<String>,
    /// Closed tabs, most recent last, kept for reopening.
    closed: Vec<SavedTab>,
    /// Where Visual Studio Code is installed, and its logo in the dark and
    /// light shades' ink.
    code_app: Option<String>,
    code_icon: [Option<Retained<NSBitmapImageRep>>; 2],
    /// Ticks a requested reload has waited so far.
    reload_wait: Option<u32>,
    handoff: Vec<Handoff>,
    /// This copy took its tabs over from an older one.
    pub reloaded: bool,
}

/// Seconds since 1970.
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".into())
}

fn is_word(c: char) -> bool {
    !c.is_whitespace() && !"\"'`()[]{}<>|;,".contains(c)
}

impl App {
    pub fn new(saved: Saved, width: f64, height: f64) -> App {
        let mut app = App {
            tabs: Vec::new(),
            active: 0,
            next_id: saved.tabs.iter().map(|t| t.id + 1).max().unwrap_or(1),
            fonts: Fonts::new(saved.settings.font_size),
            settings: saved.settings,
            hits: Vec::new(),
            hover: None,
            settings_open: false,
            rename: None,
            drag: Drag::None,
            size: (width, height),
            frame: saved.frame,
            focused: true,
            dirty: true,
            state_dirty: false,
            ticks: 0,
            last_cell: (0, 0),
            mouse: (0.0, 0.0),
            resize_at: None,
            link: Vec::new(),
            timer_shown: 0,
            flash_until: 0,
            find: None,
            closed: Vec::new(),
            code_app: None,
            code_icon: [None, None],
            reload_wait: None,
            handoff: take_handoff(),
            reloaded: false,
        };
        app.reloaded = !app.handoff.is_empty();
        app.code_app = gfx::app_path(VSCODE);
        if let Some(code) = &app.code_app {
            app.code_icon = [&DARK, &LIGHT].map(|th| gfx::app_glyph(code, a(th.ink, 0.82)));
        }
        store::prune_history(&saved.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
        store::forget_reported_folders();
        for tab in &saved.tabs {
            app.open_tab(Some(tab));
        }
        app.handoff.clear();
        if app.tabs.is_empty() {
            app.open_tab(None);
        }
        app.active = saved.active.min(app.tabs.len() - 1);
        app
    }

    fn theme(&self) -> &'static Theme {
        if self.settings.light { &LIGHT } else { &DARK }
    }

    // ---- layout ----

    /// Area the terminal text is drawn in.
    fn term_rect(&self) -> (f64, f64, f64, f64) {
        let (w, h) = self.size;
        if self.settings.tabs_left { (SIDE, STRIP, w - SIDE, h - STRIP) } else { (0.0, BAR, w, h - BAR) }
    }

    fn grid_size(&self) -> (usize, usize) {
        let (_, _, w, h) = self.term_rect();
        let cols = ((w - 2.0 * PAD) / self.fonts.cw).floor().max(2.0) as usize;
        let rows = ((h - 2.0 * PAD) / self.fonts.ch).floor().max(1.0) as usize;
        (cols, rows)
    }

    /// Notes a new window size. The shells are told once resizing pauses, so
    /// they don't redraw on every step of a drag.
    fn resized(&mut self, width: f64, height: f64) {
        if (width, height) != self.size {
            self.size = (width, height);
            self.resize_at = Some(self.ticks + RESIZE_PAUSE);
            self.dirty = true;
        }
    }

    fn relayout(&mut self) {
        let (cols, rows) = self.grid_size();
        for tab in &mut self.tabs {
            if tab.term.cols != cols || tab.term.rows != rows {
                tab.term.resize(cols, rows);
                if let Some(pty) = &tab.pty {
                    pty.resize(cols, rows);
                }
            }
        }
        self.dirty = true;
    }

    // ---- tabs ----

    /// Opens a tab after the active one: a saved one, or a new one in the
    /// active tab's folder.
    fn open_tab(&mut self, saved: Option<&SavedTab>) {
        let (cols, rows) = self.grid_size();
        let theme = self.theme();
        let (id, name, mut cwd) = match saved {
            Some(s) => (s.id, s.name.clone(), s.cwd.clone()),
            None => {
                self.next_id += 1;
                (self.next_id - 1, String::new(), self.tabs.get(self.active).map_or_else(home, |t| t.cwd.clone()))
            }
        };
        if !std::path::Path::new(&cwd).is_dir() {
            cwd = home();
        }
        let snapshot = store::take_snapshot(id);
        let passed = self.handoff.iter().find(|h| h.id == id);
        let mut pty = passed.and_then(|h| Pty::adopt(h.fd, h.pid));
        let mut startup = None;
        let mut term = match (passed, &pty) {
            (Some(h), Some(pty)) => {
                let mut term = Term::new(h.cols, h.rows);
                term.feed(&snapshot);
                term.out.clear();
                term.resize(cols, rows);
                pty.resize(cols, rows);
                term
            }
            _ => {
                let mut term = Term::new(cols, rows);
                term.feed(&store::load_history(id));
                match Pty::spawn(cols, rows, &cwd) {
                    Ok(new) => (pty, startup) = (Some(new), store::take_command(id)),
                    Err(err) => term.feed(format!("Could not start the shell: {err}\r\n").as_bytes()),
                }
                term
            }
        };
        (term.fg_rgb, term.bg_rgb) = (theme.fg, theme.bg);
        let tab = Tab {
            id,
            term,
            pty,
            name,
            auto_name: String::new(),
            cwd,
            sel: None,
            scroll_acc: 0.0,
            history_dirty: false,
            sync_wait: 0,
            running_since: None,
            startup,
            idle: None,
            burst: 0,
            unseen: false,
        };
        self.active = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(self.active, tab);
        self.refresh_names();
        self.state_dirty = true;
        self.dirty = true;
    }

    /// Closes a tab, keeping it for reopening. Quits after the last one.
    fn close_tab(&mut self, i: usize) -> Action {
        if i >= self.tabs.len() {
            return Action::None;
        }
        let tab = self.tabs.remove(i);
        store::save_history(tab.id, &tab.term.dump(HISTORY_LINES));
        self.closed.push(tab.saved());
        self.rename = None;
        if self.active > i || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.state_dirty = true;
        self.dirty = true;
        if self.tabs.is_empty() {
            self.save();
            return Action::Quit;
        }
        Action::None
    }

    fn reopen_tab(&mut self) {
        if let Some(tab) = self.closed.pop() {
            self.open_tab(Some(&tab));
        }
    }

    fn switch_tab(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.active {
            self.active = i;
            self.state_dirty = true;
            self.dirty = true;
        }
    }

    /// Switches to the next tab, or the previous one, wrapping round.
    fn cycle_tab(&mut self, back: bool) {
        let n = self.tabs.len();
        self.switch_tab((self.active + if back { n - 1 } else { 1 }) % n);
    }

    fn set_name(&mut self, i: usize, name: &str) {
        if let Some(tab) = self.tabs.get_mut(i) {
            tab.name = name.trim().to_string();
            self.state_dirty = true;
        }
    }

    fn refresh_names(&mut self) {
        for tab in &mut self.tabs {
            let Some(pty) = &tab.pty else { continue };
            let front = pty.foreground();
            // A folder reported by a program lasts until the shell is back in front.
            if front.is_none() {
                tab.term.cwd = None;
            }
            if let Some(cwd) = tab.term.cwd.clone().or_else(|| pty.cwd()).filter(|cwd| *cwd != tab.cwd) {
                tab.cwd = cwd;
                self.dirty = true;
                self.state_dirty = true;
            }
            let (name, since) = match front {
                Some((name, since)) => (name, Some(since)),
                None => {
                    let folder = tilde(&tab.cwd);
                    (folder.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("/").to_string(), None)
                }
            };
            if (&name, since) != (&tab.auto_name, tab.running_since) {
                (tab.auto_name, tab.running_since) = (name, since);
                self.dirty = true;
            }
        }
    }

    /// Tabs that finished printing while nobody was looking.
    pub fn unseen(&self) -> usize {
        self.tabs.iter().filter(|t| t.unseen).count()
    }

    // ---- saving ----

    pub fn save(&mut self) {
        let saved = Saved {
            settings: self.settings.clone(),
            tabs: self.tabs.iter().map(Tab::saved).collect(),
            active: self.active,
            frame: self.frame,
        };
        store::save(&saved);
        for tab in &mut self.tabs {
            if tab.history_dirty {
                store::save_history(tab.id, &tab.term.dump(HISTORY_LINES));
                tab.history_dirty = false;
            }
        }
        self.state_dirty = false;
    }

    /// Starts the copy of dterm now on disk and passes it every tab with its
    /// shell still running. Returns true once the new copy has the tabs, after
    /// which this copy must exit without touching them.
    pub fn hand_over(&mut self) -> bool {
        self.reload_wait = None;
        let Ok(exe) = std::env::current_exe() else { return false };
        self.save();
        let mut list = Vec::new();
        for tab in &mut self.tabs {
            let Some(pty) = tab.pty.as_mut() else { continue };
            pty.flush();
            pty.pass_on(true);
            store::save_snapshot(tab.id, &tab.term.snapshot());
            list.push(format!("{}:{}:{}:{}:{}", tab.id, pty.fd(), pty.pid, tab.term.cols, tab.term.rows));
        }
        let mut child = std::process::Command::new(exe).env(HANDOFF, list.join(",")).spawn().ok();
        let start = std::time::Instant::now();
        let taken = loop {
            let Some(new) = child.as_mut() else { break false };
            if !self.tabs.iter().any(|t| store::has_snapshot(t.id)) {
                break true;
            }
            if !matches!(new.try_wait(), Ok(None)) {
                break false;
            }
            if start.elapsed() > RELOAD_TIMEOUT {
                let _ = new.kill();
                let _ = new.wait();
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        if !taken {
            for tab in &self.tabs {
                store::take_snapshot(tab.id);
                if let Some(pty) = &tab.pty {
                    pty.pass_on(false);
                }
            }
        }
        taken
    }

    // ---- periodic work ----

    /// Reads shell output and does housekeeping. Returns whether to redraw.
    pub fn tick(&mut self, width: f64, height: f64, focused: bool, frame: [f64; 4]) -> (bool, Action) {
        self.ticks += 1;
        self.resized(width, height);
        if self.resize_at.is_some_and(|at| self.ticks >= at) {
            self.resize_at = None;
            self.relayout();
        }
        if self.frame != Some(frame) {
            self.frame = Some(frame);
            self.state_dirty = true;
        }
        if focused != self.focused {
            self.focused = focused;
            self.dirty = true;
        }

        let mut buf = [0u8; 65536];
        let mut closed = Vec::new();
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            let Some(pty) = tab.pty.as_mut() else { continue };
            for _ in 0..16 {
                match pty.read(&mut buf) {
                    pty::Read::Data(n) => {
                        self.dirty |= tab.idle.is_none_or(|idle| idle >= QUIET);
                        tab.idle = Some(0);
                        tab.term.feed(&buf[..n]);
                        tab.history_dirty = true;
                        self.state_dirty = true;
                    }
                    pty::Read::Empty => break,
                    pty::Read::Closed => {
                        closed.push(i);
                        break;
                    }
                }
            }
            let watched = i == self.active && self.focused;
            tab.unseen &= !watched;
            if let Some(idle) = tab.idle.as_mut() {
                *idle = idle.saturating_add(1);
                if *idle < QUIET {
                    tab.burst += 1;
                } else if *idle == QUIET {
                    tab.unseen |= !watched && tab.burst >= NOTABLE;
                    tab.burst = 0;
                    self.dirty = true;
                    if let Some(command) = tab.startup.take() {
                        pty.write(format!("{command}\r").as_bytes());
                    }
                }
            }
            if !tab.term.out.is_empty() {
                let reply = std::mem::take(&mut tab.term.out);
                pty.write(&reply);
            }
            pty.flush();
            if tab.term.dirty {
                if tab.term.sync && tab.sync_wait < SYNC_LIMIT {
                    tab.sync_wait += 1;
                } else {
                    tab.term.dirty = false;
                    tab.sync_wait = 0;
                    self.dirty = true;
                }
            }
        }
        for i in closed.into_iter().rev() {
            if self.close_tab(i) == Action::Quit {
                return (false, Action::Quit);
            }
        }

        if self.ticks % 50 == 0 {
            self.refresh_names();
            pty::reap();
        }
        if self.ticks % 300 == 0 && self.state_dirty {
            self.save();
        }
        let timing = self.tabs.get(self.active).is_some_and(|t| t.running_since.is_some());
        self.dirty |= (timing && now() != self.timer_shown) || self.ticks == self.flash_until;
        if let Some(waited) = self.reload_wait {
            if waited >= RELOAD_WAIT || self.tabs.iter().all(|t| t.term.at_rest()) {
                self.reload_wait = None;
                return (false, Action::Reload);
            }
            self.reload_wait = Some(waited + 1);
        }
        (std::mem::take(&mut self.dirty), Action::None)
    }


    // ---- clipboard ----

    fn selection_text(&self) -> Option<String> {
        let tab = self.tabs.get(self.active)?;
        let sel = tab.sel.filter(|s| !s.is_empty())?;
        let off = tab.term.scrolled_off;
        let (s, e) = sel.ordered();
        if e.0 < off {
            return None;
        }
        let start = if s.0 < off { (0, 0) } else { (s.0 - off, s.1) };
        Some(tab.term.text_range(start, (e.0 - off, e.1)))
    }

    fn copy(&mut self) {
        if let Some(text) = self.selection_text().filter(|t| !t.is_empty()) {
            set_clipboard(&text);
        }
    }

    fn paste(&mut self) {
        let board = NSPasteboard::generalPasteboard();
        let plain = || unsafe { board.stringForType(NSPasteboardTypeString) }.map(|s| s.to_string());
        self.dirty = true;
        if let Some(field) = self.find.as_mut().or(self.rename.as_mut().map(|(_, name)| name)) {
            field.extend(plain().unwrap_or_default().chars().filter(is_text));
            return self.search(None);
        }
        let text = copied_files(&board).or_else(plain).filter(|t| !t.is_empty()).or_else(|| copied_picture(&board));
        let Some(text) = text else { return };
        let text = text.replace("\r\n", "\n").replace('\n', "\r");
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if tab.term.bracketed_paste {
            let clean = text.replace('\x1b', "");
            tab.send(format!("\x1b[200~{clean}\x1b[201~").as_bytes());
        } else {
            tab.send(text.as_bytes());
        }
        tab.term.view_offset = 0;
    }

    fn select_all(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let t = &tab.term;
        tab.sel = Some(Sel::span((t.scrolled_off, 0), (t.scrolled_off + t.total_lines() - 1, t.cols)));
        self.dirty = true;
    }

    /// Selects a match for the text in the find field and scrolls to it: the
    /// newest one, or the next newer (true) or older (false) than the current.
    fn search(&mut self, newer: Option<bool>) {
        let (Some(query), Some(tab)) = (&self.find, self.tabs.get_mut(self.active)) else { return };
        let t = &mut tab.term;
        let off = t.scrolled_off;
        let from = match (newer, tab.sel) {
            (Some(_), Some(sel)) => (sel.ordered().0.0.saturating_sub(off), sel.ordered().0.1),
            _ => (t.total_lines(), 0),
        };
        let found = t.find(query, from, newer == Some(true));
        tab.sel = found.map(|(line, start, end)| Sel::span((off + line, start), (off + line, end)));
        if let Some((line, ..)) = found {
            t.view_offset = (t.scrollback.len() + t.rows / 2).saturating_sub(line).min(t.scrollback.len());
        }
    }

    fn clear(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.term.clear_scrollback();
        tab.sel = None;
        tab.send(b"\x0c");
        self.dirty = true;
    }

    pub fn has_selection(&self) -> bool {
        self.tabs.get(self.active).and_then(|t| t.sel).is_some_and(|s| !s.is_empty())
    }

    // ---- keyboard ----

    /// Handles a key pressed with Command held. Returns None if unused.
    pub fn shortcut(&mut self, key: &str, mods: Mods) -> Option<Action> {
        let n = self.tabs.len();
        match key {
            "t" if mods.shift => self.reopen_tab(),
            "t" => self.open_tab(None),
            "w" => return Some(self.close_tab(self.active)),
            "f" => self.find = if self.find.is_some() { None } else { Some(String::new()) },
            "g" => self.search(Some(mods.shift)),
            "q" => return Some(Action::Quit),
            "m" => return Some(Action::Minimize),
            "h" => return Some(Action::Hide),
            "c" => self.copy(),
            "v" => self.paste(),
            "a" => self.select_all(),
            "k" => self.clear(),
            // Reloads at the next moment no program is mid-print.
            "r" if mods.shift => self.reload_wait = self.reload_wait.or(Some(0)),
            "," => self.settings_open = !self.settings_open,
            "{" | "[" if mods.shift => self.cycle_tab(true),
            "}" | "]" if mods.shift => self.cycle_tab(false),
            "=" | "+" => return Some(self.set_font_size(self.settings.font_size + 1.0)),
            "-" => return Some(self.set_font_size(self.settings.font_size - 1.0)),
            "0" => return Some(self.set_font_size(13.0)),
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" => self.switch_tab(key.parse::<usize>().unwrap() - 1),
            "9" => self.switch_tab(n - 1),
            _ => return None,
        }
        self.dirty = true;
        Some(Action::None)
    }

    fn set_font_size(&mut self, size: f64) -> Action {
        self.settings.font_size = size.clamp(8.0, 32.0);
        self.fonts = Fonts::new(self.settings.font_size);
        self.relayout();
        self.state_dirty = true;
        Action::None
    }

    pub fn key_down(&mut self, code: u16, chars: &str, mods: Mods) -> Action {
        self.dirty = true;
        if self.settings_open {
            if code == 53 {
                self.settings_open = false;
            }
            return Action::None;
        }
        if self.find.is_some() {
            match code {
                53 => self.find = None,
                36 | 76 => self.search(Some(mods.shift)),
                _ => {
                    type_into(self.find.as_mut().unwrap(), code, chars);
                    self.search(None);
                }
            }
            return Action::None;
        }
        if let Some((i, mut name)) = self.rename.take() {
            match code {
                53 => {}
                36 | 76 => self.set_name(i, &name),
                _ => {
                    type_into(&mut name, code, chars);
                    self.rename = Some((i, name));
                }
            }
            return Action::None;
        }

        if code == 48 && mods.ctrl {
            self.cycle_tab(mods.shift);
            return Action::None;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return Action::None };
        if mods.shift && (code == 116 || code == 121) {
            let page = tab.term.rows.saturating_sub(1) as isize;
            tab.term.scroll_view(if code == 116 { page } else { -page });
            return Action::None;
        }

        let m = 1 + mods.shift as u8 + 2 * mods.opt as u8 + 4 * mods.ctrl as u8;
        let app_cursor = tab.term.app_cursor;
        let arrow = |c: char| {
            if m > 1 {
                format!("\x1b[1;{m}{c}")
            } else if app_cursor {
                format!("\x1bO{c}")
            } else {
                format!("\x1b[{c}")
            }
        };
        let tilde = |k: u8| if m > 1 { format!("\x1b[{k};{m}~") } else { format!("\x1b[{k}~") };
        let plain = |s: &str| s.to_string();
        let bytes: String = match code {
            123 if mods.cmd => plain("\x01"),
            124 if mods.cmd => plain("\x05"),
            123 if mods.opt && m == 3 => plain("\x1bb"),
            124 if mods.opt && m == 3 => plain("\x1bf"),
            126 => arrow('A'),
            125 => arrow('B'),
            124 => arrow('C'),
            123 => arrow('D'),
            115 => arrow('H'),
            119 => arrow('F'),
            116 => tilde(5),
            121 => tilde(6),
            117 => tilde(3),
            51 if mods.opt => plain("\x1b\x7f"),
            51 if mods.cmd => plain("\x15"),
            51 => plain("\x7f"),
            36 | 76 if mods.shift => plain("\n"),
            36 | 76 if mods.opt => plain("\x1b\r"),
            36 | 76 => plain("\r"),
            48 if mods.shift => plain("\x1b[Z"),
            48 => plain("\t"),
            53 => plain("\x1b"),
            122 => plain("\x1bOP"),
            120 => plain("\x1bOQ"),
            99 => plain("\x1bOR"),
            118 => plain("\x1bOS"),
            96 => tilde(15),
            97 => tilde(17),
            98 => tilde(18),
            100 => tilde(19),
            101 => tilde(20),
            109 => tilde(21),
            103 => tilde(23),
            111 => tilde(24),
            _ if mods.cmd => String::new(),
            _ => chars.chars().filter(|c| !('\u{f700}'..='\u{f8ff}').contains(c)).collect(),
        };
        if !bytes.is_empty() {
            tab.send(bytes.as_bytes());
            tab.term.view_offset = 0;
            tab.sel = None;
        }
        Action::None
    }

    // ---- mouse ----

    fn hit(&self, x: f64, y: f64) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h)
    }

    /// Cell under a point, clamped to the grid.
    fn cell_at(&self, x: f64, y: f64) -> (usize, usize) {
        let (tx, ty, _, _) = self.term_rect();
        let (cols, rows) = self.grid_size();
        let col = ((x - tx - PAD) / self.fonts.cw).floor().clamp(0.0, cols as f64 - 1.0) as usize;
        let row = ((y - ty - PAD) / self.fonts.ch).floor().clamp(0.0, rows as f64 - 1.0) as usize;
        (col, row)
    }

    /// Selection position under a point: line number and the gap between cells.
    fn caret_at(&self, x: f64, y: f64) -> (usize, usize) {
        let (tx, _, _, _) = self.term_rect();
        let (cols, _) = self.grid_size();
        let (_, row) = self.cell_at(x, y);
        let col = ((x - tx - PAD) / self.fonts.cw).round().clamp(0.0, cols as f64) as usize;
        let t = &self.tabs[self.active].term;
        (t.scrolled_off + t.scrollback.len() - t.view_offset + row, col)
    }

    /// Start and end of the word or line around a position.
    fn unit_at(&self, pos: (usize, usize), by_line: bool) -> ((usize, usize), (usize, usize)) {
        let t = &self.tabs[self.active].term;
        let Some(row) = pos.0.checked_sub(t.scrolled_off).and_then(|i| t.line(i)) else { return (pos, pos) };
        let len = row.cells.len();
        if by_line {
            return ((pos.0, 0), (pos.0, len));
        }
        let at = pos.1.min(len.saturating_sub(1));
        let word = |i: usize| is_word(row.cells[i].ch) || row.cells[i].flags & term::WIDE_CONT != 0;
        if !word(at) {
            return ((pos.0, at), (pos.0, at + 1));
        }
        let mut s = at;
        while s > 0 && word(s - 1) {
            s -= 1;
        }
        let mut e = at + 1;
        while e < len && word(e) {
            e += 1;
        }
        ((pos.0, s), (pos.0, e))
    }

    /// The web address or existing file path under a point, with the cells
    /// (line, column) it covers. Follows links that continue onto the next rows.
    fn link_at(&self, x: f64, y: f64) -> Option<(String, Vec<(usize, usize)>)> {
        let t = &self.tabs.get(self.active)?.term;
        let (col, row) = self.cell_at(x, y);
        let idx = t.scrollback.len() - t.view_offset.min(t.scrollback.len()) + row;
        let text_end = |r: &term::Row| r.cells.iter().take(t.cols).rposition(|c| c.ch != ' ').map_or(0, |i| i + 1);
        // A row runs on into the next if it wrapped or its text reaches the right edge.
        let runs_on = |r: &term::Row| r.wrapped || text_end(r) + 4 >= t.cols;
        let (mut first, mut last) = (idx, idx);
        for _ in 0..12 {
            if first > 0 && t.line(first - 1).is_some_and(runs_on) {
                first -= 1;
            }
            if t.line(last).is_some_and(runs_on) && t.line(last + 1).is_some() {
                last += 1;
            }
        }

        let mut chars: Vec<(char, usize, usize)> = Vec::new();
        for li in first..=last {
            let line = t.line(li)?;
            let end = if line.wrapped { line.cells.len().min(t.cols) } else { text_end(line) };
            // Skip the indent of a continuation row the program wrapped itself.
            let mut started = li == first || t.line(li - 1).is_some_and(|p| p.wrapped);
            for (c, cell) in line.cells[..end].iter().enumerate() {
                if cell.flags & term::WIDE_CONT != 0 || (!started && cell.ch == ' ') {
                    continue;
                }
                started = true;
                chars.push((cell.ch, li, c));
            }
        }

        let is_url = |c: char| {
            !c.is_whitespace() && !c.is_control() && !"\"<>`{}|^".contains(c) && !('\u{2500}'..='\u{259f}').contains(&c)
        };
        let starts = |i: usize, scheme: &str| {
            scheme.chars().enumerate().all(|(k, sc)| chars.get(i + k).is_some_and(|c| c.0 == sc))
        };
        let mut i = 0;
        while i < chars.len() {
            if !["https://", "http://", "file://"].iter().any(|s| starts(i, s)) {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < chars.len() && is_url(chars[j].0) {
                j += 1;
            }
            let (round, square) = (chars[i..j].iter().any(|x| x.0 == '('), chars[i..j].iter().any(|x| x.0 == '['));
            while j > i {
                let lastc = chars[j - 1].0;
                let stray = ".,;:!?'".contains(lastc) || (lastc == ')' && !round) || (lastc == ']' && !square);
                if !stray {
                    break;
                }
                j -= 1;
            }
            if chars[i..j].iter().any(|&(_, li, c)| li == idx && c == col) {
                let url: String = chars[i..j].iter().map(|c| c.0).collect();
                let cells = chars[i..j].iter().map(|&(_, li, c)| (t.scrolled_off + li, c)).collect();
                return Some((url, cells));
            }
            i = j.max(i + 1);
        }

        // No web address: look for a file or folder path that exists.
        let cwd = &self.tabs.get(self.active)?.cwd;
        let at = chars.iter().position(|&(_, li, c)| li == idx && c == col)?;
        let is_path = |c: char| is_url(c) && !"'()[]=,;:".contains(c);
        if !is_path(chars[at].0) {
            return None;
        }
        let (mut i, mut j) = (at, at + 1);
        while i > 0 && is_path(chars[i - 1].0) {
            i -= 1;
        }
        while j < chars.len() && is_path(chars[j].0) {
            j += 1;
        }
        // The part on the pointer's own row, in case unrelated rows were joined.
        let (mut ri, mut rj) = (at, at + 1);
        while ri > i && chars[ri - 1].1 == idx {
            ri -= 1;
        }
        while rj < j && chars[rj].1 == idx {
            rj += 1;
        }
        for (i, mut j) in [(i, j), (ri, rj)] {
            loop {
                let text: String = chars[i..j].iter().map(|c| c.0).collect();
                if let Some(path) = existing_path(&text, cwd) {
                    let cells = chars[i..j].iter().map(|&(_, li, c)| (t.scrolled_off + li, c)).collect();
                    return Some((path, cells));
                }
                // Drop sentence punctuation after the path and try again.
                if j - 1 > at && ".!?".contains(chars[j - 1].0) {
                    j -= 1;
                } else {
                    break;
                }
            }
        }
        None
    }

    /// Underlines the link under the pointer while Command is held.
    pub fn update_link(&mut self, mods: Mods) {
        let (x, y) = self.mouse;
        let link = if mods.cmd && !self.settings_open && self.hit(x, y).is_none() {
            self.link_at(x, y).map(|(_, cells)| cells).unwrap_or_default()
        } else {
            Vec::new()
        };
        if link != self.link {
            self.link = link;
            self.dirty = true;
        }
    }

    fn report_mouse(&mut self, button: u8, x: f64, y: f64, press: bool) {
        let (col, row) = self.cell_at(x, y);
        self.last_cell = (col, row);
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if tab.term.mouse_sgr {
            let end = if press { 'M' } else { 'm' };
            tab.send(format!("\x1b[<{};{};{}{}", button, col + 1, row + 1, end).as_bytes());
        } else if col < 223 && row < 223 {
            let b = if press { button } else { 3 };
            tab.send(&[0x1b, b'[', b'M', 32 + b, 33 + col as u8, 33 + row as u8]);
        }
    }

    fn wants_mouse(&self, mods: Mods) -> bool {
        !mods.shift && self.tabs.get(self.active).is_some_and(|t| t.term.mouse_mode > 0)
    }

    pub fn mouse_down(&mut self, x: f64, y: f64, clicks: i64, button: u8, mods: Mods) -> Action {
        self.dirty = true;
        let hit = self.hit(x, y);
        if let Some((i, name)) = self.rename.take() {
            if hit == Some(Hit::Tab(i)) {
                self.rename = Some((i, name));
                return Action::None;
            }
            self.set_name(i, &name);
        }
        let Some(hit) = hit else {
            return self.terminal_down(x, y, clicks, button, mods);
        };
        if button != 0 {
            return Action::None;
        }
        match hit {
            Hit::Close => return Action::Quit,
            Hit::Min => return Action::Minimize,
            Hit::Zoom => return Action::Zoom,
            Hit::Chrome => return if clicks == 2 { Action::Zoom } else { Action::DragWindow },
            Hit::Tab(i) => {
                if clicks == 2 {
                    self.rename = Some((i, self.tabs[i].title().to_string()));
                } else {
                    self.switch_tab(i);
                    self.drag = Drag::Tab(i);
                }
            }
            Hit::TabClose(i) => return self.close_tab(i),
            Hit::NewTab => self.open_tab(None),
            Hit::Folder | Hit::Code | Hit::Path => {
                let Some(cwd) = self.tabs.get(self.active).map(|t| t.cwd.as_str()) else { return Action::None };
                match hit {
                    Hit::Folder => open(&[cwd]),
                    // Its own launcher opens the folder; `open` only brings the app forward.
                    Hit::Code => {
                        let launcher = format!("{}/Contents/Resources/app/bin/code", self.code_app.as_deref().unwrap_or(""));
                        let _ = std::process::Command::new(launcher).arg(cwd).spawn();
                    }
                    _ => {
                        set_clipboard(cwd);
                        self.flash_until = self.ticks + FLASH;
                    }
                }
            }
            Hit::Gear => self.settings_open = !self.settings_open,
            Hit::Backdrop => self.settings_open = false,
            Hit::Panel => {}
            Hit::Tint | Hit::Blur => {
                self.drag = Drag::Slider(hit);
                return self.slide(hit, x);
            }
            Hit::FontMinus => return self.set_font_size(self.settings.font_size - 1.0),
            Hit::FontPlus => return self.set_font_size(self.settings.font_size + 1.0),
            Hit::TabsTop | Hit::TabsLeft => {
                self.settings.tabs_left = hit == Hit::TabsLeft;
                self.relayout();
                self.state_dirty = true;
            }
            Hit::Dark | Hit::Light => {
                self.settings.light = hit == Hit::Light;
                let theme = self.theme();
                for tab in &mut self.tabs {
                    tab.term.fg_rgb = theme.fg;
                    tab.term.bg_rgb = theme.bg;
                }
                self.state_dirty = true;
                return Action::Apply;
            }
            Hit::CopySel => {
                self.settings.copy_on_select = !self.settings.copy_on_select;
                self.state_dirty = true;
            }
        }
        Action::None
    }

    fn terminal_down(&mut self, x: f64, y: f64, clicks: i64, button: u8, mods: Mods) -> Action {
        if self.tabs.is_empty() {
            return Action::None;
        }
        if mods.cmd && button == 0 {
            if let Some((link, _)) = self.link_at(x, y) {
                open_link(&link);
                return Action::None;
            }
        }
        if self.wants_mouse(mods) {
            self.report_mouse(button, x, y, true);
            self.drag = Drag::Report(button);
            return Action::None;
        }
        match button {
            1 => return Action::Menu,
            2 => {
                self.paste();
                return Action::None;
            }
            _ => {}
        }
        let pos = self.caret_at(x, y);
        let sel = if mods.shift && self.tabs[self.active].sel.is_some() {
            Sel { head: pos, ..self.tabs[self.active].sel.unwrap() }
        } else if clicks >= 2 {
            let by_line = clicks >= 3;
            let (s, e) = self.unit_at(pos, by_line);
            Sel { anchor: s, head: e, origin: Some((s, e)), by_line }
        } else {
            Sel::span(pos, pos)
        };
        self.tabs[self.active].sel = Some(sel);
        self.drag = Drag::Select;
        Action::None
    }

    fn slide(&mut self, which: Hit, x: f64) -> Action {
        let Some((r, _)) = self.hits.iter().find(|(_, h)| *h == which) else { return Action::None };
        let v = ((x - r.origin.x - 6.0) / (r.size.width - 12.0)).clamp(0.0, 1.0);
        if which == Hit::Tint {
            self.settings.tint = v;
        } else {
            self.settings.blur = v;
        }
        self.state_dirty = true;
        self.dirty = true;
        Action::Apply
    }

    pub fn mouse_dragged(&mut self, x: f64, y: f64) -> Action {
        match self.drag {
            Drag::Slider(which) => return self.slide(which, x),
            Drag::Tab(from) => {
                if let Some(Hit::Tab(to) | Hit::TabClose(to)) = self.hit(x, y) {
                    if to != from && from < self.tabs.len() && to < self.tabs.len() {
                        let tab = self.tabs.remove(from);
                        self.tabs.insert(to, tab);
                        self.active = to;
                        self.drag = Drag::Tab(to);
                        self.state_dirty = true;
                        self.dirty = true;
                    }
                }
            }
            Drag::Report(button) => {
                let moved = self.cell_at(x, y) != self.last_cell;
                if moved && self.tabs.get(self.active).is_some_and(|t| t.term.mouse_mode >= 2) {
                    self.report_mouse(button + 32, x, y, true);
                }
            }
            Drag::Select => {
                let (_, ty, _, th) = self.term_rect();
                let term = &mut self.tabs[self.active].term;
                term.scroll_view((y < ty) as isize - (y > ty + th) as isize);
                let pos = self.caret_at(x, y);
                let Some(mut sel) = self.tabs[self.active].sel else { return Action::None };
                match sel.origin {
                    Some((s, e)) => {
                        let (ws, we) = self.unit_at(pos, sel.by_line);
                        if pos < s {
                            sel.anchor = e;
                            sel.head = ws;
                        } else {
                            sel.anchor = s;
                            sel.head = we.max(e);
                        }
                    }
                    None => sel.head = pos,
                }
                self.tabs[self.active].sel = Some(sel);
                self.dirty = true;
            }
            Drag::None => {}
        }
        Action::None
    }

    pub fn mouse_up(&mut self, x: f64, y: f64) -> Action {
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Report(button) => self.report_mouse(button, x, y, false),
            Drag::Select => {
                if self.settings.copy_on_select {
                    self.copy();
                }
            }
            _ => {}
        }
        Action::None
    }

    pub fn mouse_moved(&mut self, x: f64, y: f64, mods: Mods) {
        self.mouse = (x, y);
        self.update_link(mods);
        let hover = self.hit(x, y);
        if hover != self.hover {
            self.hover = hover;
            self.dirty = true;
        }
        if hover.is_none() && self.tabs.get(self.active).is_some_and(|t| t.term.mouse_mode == 3) {
            if self.cell_at(x, y) != self.last_cell {
                self.report_mouse(35, x, y, true);
            }
        }
    }

    /// Scrolls by `dy`: points when `precise`, otherwise wheel notches.
    pub fn scroll(&mut self, dy: f64, precise: bool, x: f64, y: f64, mods: Mods) {
        if self.settings_open || self.hit(x, y).is_some() {
            return;
        }
        let ch = self.fonts.ch;
        let wants_mouse = self.wants_mouse(mods);
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.scroll_acc += if precise { dy / ch } else { dy * 3.0 };
        let lines = tab.scroll_acc.trunc();
        if lines == 0.0 {
            return;
        }
        tab.scroll_acc -= lines;
        let up = lines > 0.0;
        let count = lines.abs() as usize;
        if wants_mouse {
            for _ in 0..count.min(20) {
                self.report_mouse(if up { 64 } else { 65 }, x, y, true);
            }
        } else if tab.term.alt_active() {
            let key: &[u8] = match (up, tab.term.app_cursor) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            for _ in 0..count.min(20) {
                tab.send(key);
            }
        } else {
            tab.term.scroll_view(lines as isize);
        }
    }

    // ---- drawing ----

    pub fn draw(&mut self, width: f64, height: f64) {
        self.resized(width, height);
        self.hits.clear();
        let (w, h) = self.size;
        let th = self.theme();
        let tint = self.settings.tint;

        // Glass: base colour, then a sky-to-sea wash.
        fill(rect(0.0, 0.0, w, h), a(th.base, tint));
        gradient(rect(0.0, 0.0, w, h), (0.25, 0.70, 1.0, 0.12), (0.35, 0.90, 0.65, 0.07), false);

        self.draw_terminal();
        self.draw_find();
        if self.settings.tabs_left {
            self.draw_sidebar();
        } else {
            self.draw_bar();
        }

        // Bright rim, like the edge of a pane of glass.
        outline(rect(0.0, 0.0, w, h), a(WHITE, 0.22));
        fill(rect(0.0, 0.0, w, 1.0), a(WHITE, 0.30));

        if self.settings_open {
            self.draw_settings();
        }
    }

    fn hovered(&self, hit: Hit) -> bool {
        self.hover == Some(hit)
    }

    /// Close, minimise and zoom buttons.
    fn draw_window_buttons(&mut self) {
        let th = self.theme();
        let colors = [(1.0, 0.42, 0.48), (1.0, 0.80, 0.35), (0.45, 0.90, 0.55)];
        for (i, hit) in [Hit::Close, Hit::Min, Hit::Zoom].into_iter().enumerate() {
            let r = rect(12.0 + i as f64 * 19.0, (BAR - 12.0) / 2.0, 12.0, 12.0);
            let body = if self.hovered(hit) { a(colors[i], 0.95) } else { a(th.ink, 0.22) };
            gfx::oval(r, body);
            // Glossy highlight on the upper half.
            gfx::oval(rect(r.origin.x + 2.5, r.origin.y + 1.0, 7.0, 4.5), a(WHITE, 0.45));
            gfx::oval_outline(r, a(th.ink, 0.30));
            self.hits.push((rect(r.origin.x - 4.0, 0.0, 19.0, BAR), hit));
        }
    }

    /// Draws an icon button and makes it clickable.
    fn draw_button(&mut self, hit: Hit, x: f64, y: f64, w: f64, h: f64) {
        if self.hovered(hit) || (hit == Hit::Gear && self.settings_open) {
            fill(rect(x, y, w, h), a(WHITE, 0.10));
        }
        self.hits.push((rect(x, y, w, h), hit));
        let (cx, cy) = ((x + w / 2.0).floor(), (y + h / 2.0).floor());
        let ink = a(self.theme().ink, 0.82);
        match hit {
            Hit::NewTab => {
                fill(rect(cx - 5.0, cy, 11.0, 1.0), ink);
                fill(rect(cx, cy - 5.0, 1.0, 11.0), ink);
            }
            Hit::Gear => gfx::cog(cx + 0.5, cy + 0.5, 7.5, ink),
            Hit::Folder => gfx::folder(cx, cy, ink),
            _ => match &self.code_icon[self.settings.light as usize] {
                Some(icon) => gfx::image(icon, rect(cx - 11.0, cy - 11.0, 22.0, 22.0)),
                None => gfx::code(cx, cy, ink),
            },
        }
    }

    /// Draws a one-line text box with its caret, keeping the end of the text in view.
    fn draw_field(&mut self, r: NSRect, text: &str, ink: Rgba) {
        let th = self.theme();
        let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
        fill(r, a(th.base, 0.55));
        outline(r, a(th.accent, 0.9));
        let mut shown = text.to_string();
        while self.fonts.width(&shown, Face::Ui) > w - 14.0 && !shown.is_empty() {
            shown.remove(0);
        }
        self.fonts.draw(&shown, x + 5.0, y + ((h - 15.0) / 2.0).floor(), Face::Ui, ink);
        let caret = x + 6.0 + self.fonts.width(&shown, Face::Ui);
        fill(rect(caret, y + 3.0, 1.0, h - 6.0), a(th.accent, 1.0));
    }

    fn draw_find(&mut self) {
        let Some(query) = self.find.clone() else { return };
        let th = self.theme();
        let (tx, ty, tw, _) = self.term_rect();
        let r = rect(tx + tw - 252.0, ty + 6.0, 240.0, 24.0);
        fill(r, a(th.base, 0.9));
        let missed = !query.is_empty() && !self.has_selection();
        self.draw_field(r, &query, if missed { rgb8(th.ansi[1], 1.0) } else { a(th.ink, 1.0) });
        if query.is_empty() {
            self.fonts.draw("Find", r.origin.x + 12.0, r.origin.y + 4.0, Face::Ui, a(th.ink, 0.45));
        }
    }

    fn draw_tab(&mut self, i: usize, r: NSRect, left: bool) {
        let th = self.theme();
        let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
        let active = i == self.active;
        let hovered = matches!(self.hover, Some(Hit::Tab(j) | Hit::TabClose(j)) if j == i);
        if active {
            fill(r, a(WHITE, 0.13));
            gradient(rect(x, y, w, (h / 2.0).floor()), a(WHITE, 0.26), a(WHITE, 0.06), false);
            if left {
                gradient(rect(x, y, 2.0, h), a(th.accent, 1.0), a(th.accent2, 1.0), false);
            } else {
                gradient(rect(x, y + h - 2.0, w, 2.0), a(th.accent, 1.0), a(th.accent2, 1.0), true);
            }
        } else if hovered {
            fill(r, a(WHITE, 0.07));
        }
        if !left {
            fill(rect(x + w - 1.0, y + 7.0, 1.0, h - 14.0), a(th.ink, 0.12));
        }
        self.hits.push((r, Hit::Tab(i)));

        let ty = y + ((h - 15.0) / 2.0).floor();
        let text_w = w - 12.0 - 24.0;
        if let Some((_, name)) = self.rename.clone().filter(|(j, _)| *j == i) {
            return self.draw_field(rect(x + 7.0, y + 5.0, w - 14.0, h - 10.0), &name, a(th.ink, 1.0));
        }
        let title = self.tabs[i].title().to_string();
        let shown = self.fonts.fit(&title, text_w, Face::Ui);
        self.fonts.draw(&shown, x + 12.0, ty, Face::Ui, a(th.ink, if active { 1.0 } else { 0.62 }));

        if active || hovered {
            let (cx, cy) = (x + w - 15.0, y + (h / 2.0).floor() + 0.5);
            let over = self.hovered(Hit::TabClose(i));
            if over {
                fill(rect(cx - 8.0, cy - 8.5, 16.0, 16.0), a(WHITE, 0.16));
            }
            let c = a(th.ink, if over { 1.0 } else { 0.55 });
            gfx::line(cx - 3.5, cy - 3.5, cx + 3.5, cy + 3.5, 1.2, c);
            gfx::line(cx - 3.5, cy + 3.5, cx + 3.5, cy - 3.5, 1.2, c);
            self.hits.push((rect(cx - 9.0, y, 20.0, h), Hit::TabClose(i)));
        } else {
            // Filled once the tab has finished unwatched, hollow while it prints.
            let dot = rect(x + w - 19.0, y + (h / 2.0).floor() - 3.0, 7.0, 7.0);
            if self.tabs[i].unseen {
                gfx::oval(dot, a(th.accent2, 1.0));
            } else if self.tabs[i].busy() {
                gfx::oval_outline(dot, a(th.ink, 0.5));
            }
        }
    }

    /// Draws the active tab's folder and, while a program runs in it, how
    /// long that has been, in a strip `h` tall and at most `max` wide:
    /// starting at `x`, or ending there. Clicking it copies the folder.
    /// Returns the width used.
    fn draw_status(&mut self, x: f64, h: f64, max: f64, end_at_x: bool) -> f64 {
        let Some(tab) = self.tabs.get(self.active) else { return 0.0 };
        let mut folder = if self.ticks < self.flash_until { "Copied".into() } else { tilde(&tab.cwd) };
        let mut time = String::new();
        if let Some(since) = tab.running_since {
            self.timer_shown = now();
            let secs = self.timer_shown.saturating_sub(since);
            time = match secs {
                0..60 => format!(" ({secs}s)"),
                60..3600 => format!(" ({}m {:02}s)", secs / 60, secs % 60),
                _ => format!(" ({}h {:02}m {:02}s)", secs / 3600, secs / 60 % 60, secs % 60),
            };
        }
        // The terminal font, unless it is set too large for the strip.
        let (face, line) = if self.fonts.ch <= h { (Face::Regular, self.fonts.ch) } else { (Face::Ui, 15.0) };
        // A long folder loses its leading parts; the time is always kept.
        while self.fonts.width(&format!("{folder}{time}"), face) + 16.0 > max {
            let rest = folder.trim_start_matches('…');
            match rest.char_indices().skip(1).find(|(_, c)| *c == '/') {
                Some((cut, _)) => folder = format!("…{}", &rest[cut..]),
                None => break,
            }
        }
        let text = self.fonts.fit(&format!("{folder}{time}"), max - 16.0, face);
        let width = self.fonts.width(&text, face) + 16.0;
        let left = if end_at_x { x - width + 8.0 } else { x }.floor();
        let ink = a(self.theme().ink, if self.hovered(Hit::Path) { 1.0 } else { 0.62 });
        self.fonts.draw(&text, left, ((h - line) / 2.0).floor(), face, ink);
        self.hits.push((rect(left, 0.0, width - 16.0, h), Hit::Path));
        width
    }

    fn draw_bar(&mut self) {
        let th = self.theme();
        let w = self.size.0;
        let bar = rect(0.0, 0.0, w, BAR);
        fill(bar, a(WHITE, 0.05));
        gradient(rect(0.0, 0.0, w, BAR / 2.0), a(WHITE, 0.20), a(WHITE, 0.04), false);
        fill(rect(0.0, BAR - 1.0, w, 1.0), a(th.ink, 0.16));
        self.hits.push((bar, Hit::Chrome));
        self.draw_window_buttons();

        let buttons = [(Hit::Folder, 96.0), (Hit::Code, 66.0), (Hit::Gear, 36.0)];
        for (hit, from_right) in buttons {
            self.draw_button(hit, w - from_right, 0.0, if hit == Hit::Gear { 36.0 } else { 30.0 }, BAR - 1.0);
        }
        let status_w = self.draw_status(w - 96.0, BAR - 1.0, (w / 3.0).min(320.0), true);
        let x0 = 78.0;
        let n = self.tabs.len();
        let avail = w - 96.0 - 32.0 - x0 - status_w;
        let tab_w = (avail / n as f64).clamp(44.0, 190.0).floor();
        for i in 0..n {
            self.draw_tab(i, rect(x0 + i as f64 * tab_w, 0.0, tab_w, BAR - 1.0), false);
        }
        self.draw_button(Hit::NewTab, x0 + n as f64 * tab_w, 0.0, 32.0, BAR - 1.0);
    }

    fn draw_sidebar(&mut self) {
        let th = self.theme();
        let (w, h) = self.size;
        let strip = rect(SIDE, 0.0, w - SIDE, STRIP);
        gradient(strip, a(WHITE, 0.14), a(WHITE, 0.0), false);
        self.hits.push((strip, Hit::Chrome));
        self.draw_status(SIDE + PAD, STRIP, w - SIDE - PAD, false);
        let side = rect(0.0, 0.0, SIDE, h);
        fill(side, a(WHITE, 0.05));
        gradient(rect(0.0, 0.0, SIDE, BAR / 2.0), a(WHITE, 0.20), a(WHITE, 0.04), false);
        gradient(side, a(WHITE, 0.07), a(WHITE, 0.0), true);
        fill(rect(SIDE - 1.0, 0.0, 1.0, h), a(th.ink, 0.16));
        self.hits.push((side, Hit::Chrome));
        self.draw_window_buttons();
        self.draw_button(Hit::NewTab, SIDE - 65.0, 0.0, 32.0, BAR);
        self.draw_button(Hit::Gear, SIDE - 33.0, 0.0, 32.0, BAR);
        self.draw_button(Hit::Folder, 4.0, h - BAR, 32.0, BAR);
        self.draw_button(Hit::Code, 36.0, h - BAR, 32.0, BAR);
        for i in 0..self.tabs.len() {
            self.draw_tab(i, rect(0.0, BAR + 4.0 + i as f64 * ROW, SIDE - 1.0, ROW), true);
        }
    }

    fn cell_colors(&self, cell: &term::Cell) -> (Rgba, Option<Rgba>) {
        let th = self.theme();
        let resolve = |c: Color| match c {
            Color::Default => None,
            Color::Idx(i) => Some(match i {
                0..=15 => th.ansi[i as usize],
                16..=231 => {
                    let i = i - 16;
                    let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
                    (level(i / 36), level(i / 6 % 6), level(i % 6))
                }
                _ => {
                    let v = 8 + 10 * (i - 232);
                    (v, v, v)
                }
            }),
            Color::Rgb(r, g, b) => Some((r, g, b)),
        };
        let (mut fg, mut bg) = (resolve(cell.fg), resolve(cell.bg));
        if cell.flags & term::INVERSE != 0 {
            (fg, bg) = (Some(bg.unwrap_or(th.bg)), Some(fg.unwrap_or(th.fg)));
        }
        let alpha = if cell.flags & term::DIM != 0 { 0.72 } else { 1.0 };
        (rgb8(fg.unwrap_or(th.fg), alpha), bg.map(|c| rgb8(c, 0.92)))
    }

    fn draw_terminal(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let th = self.theme();
        let t = &tab.term;
        let (tx, ty, tw, tht) = self.term_rect();
        let (ox, oy) = (tx + PAD, ty + PAD);
        let (cw, ch) = (self.fonts.cw, self.fonts.ch);
        let snap = |col: usize| ((ox + col as f64 * cw) * 2.0).round() / 2.0;
        let first = t.scrollback.len() - t.view_offset.min(t.scrollback.len());
        // Mid-resize the grid can be taller than the window: keep the bottom rows in view.
        let hidden = t.rows.saturating_sub(self.grid_size().1);
        let sel = tab.sel.filter(|s| !s.is_empty()).map(|s| s.ordered());

        let mut texts: Vec<(f64, f64, String, Face, Rgba, u16, usize)> = Vec::new();
        for r in hidden..t.rows {
            let Some(row) = t.line(first + r) else { continue };
            let y = oy + (r - hidden) as f64 * ch;
            let n = row.cells.len().min(t.cols);

            let mut c = 0;
            while c < n {
                let bg = self.cell_colors(&row.cells[c]).1;
                let start = c;
                c += 1;
                while c < n && self.cell_colors(&row.cells[c]).1 == bg {
                    c += 1;
                }
                if let Some(bg) = bg {
                    fill(rect(snap(start), y, snap(c) - snap(start), ch), bg);
                }
            }

            if let Some((s, e)) = sel {
                let line = t.scrolled_off + first + r;
                if line >= s.0 && line <= e.0 {
                    let from = if line == s.0 { s.1.min(t.cols) } else { 0 };
                    let to = if line == e.0 { e.1.min(t.cols) } else { t.cols };
                    if to > from {
                        fill(rect(snap(from), y, snap(to) - snap(from), ch), a(th.accent, 0.38));
                    }
                }
            }

            let style = |cell: &term::Cell| {
                let face = match (cell.flags & term::BOLD != 0, cell.flags & term::ITALIC != 0) {
                    (false, false) => Face::Regular,
                    (true, false) => Face::Bold,
                    (false, true) => Face::Italic,
                    (true, true) => Face::BoldItalic,
                };
                (face, self.cell_colors(cell).0, cell.flags & (term::UNDERLINE | term::STRIKE))
            };
            let skip = term::WIDE_CONT | term::HIDDEN;
            let mut c = 0;
            while c < n {
                let cell = row.cells[c];
                let lines = cell.flags & (term::UNDERLINE | term::STRIKE) != 0;
                if cell.flags & skip != 0 || (cell.ch == ' ' && !lines) {
                    c += 1;
                    continue;
                }
                let (face, color, deco) = style(&cell);
                let start = c;
                let mut s = String::new();
                if cell.ch.is_ascii() {
                    while c < n {
                        let d = &row.cells[c];
                        if !d.ch.is_ascii() || d.flags & skip != 0 || style(d) != (face, color, deco) {
                            break;
                        }
                        s.push(d.ch);
                        c += 1;
                    }
                } else if gfx::draw_box(cell.ch, rect(snap(c), y, snap(c + 1) - snap(c), ch), color) {
                    c += 1;
                    continue;
                } else {
                    s.push(cell.ch);
                    c += if cell.flags & term::WIDE != 0 { 2 } else { 1 };
                }
                let private_use = matches!(cell.ch as u32, 0xe000..=0xf8ff | 0xf0000..=0x10ffff);
                let face = if private_use { Face::Symbols } else { face };
                texts.push((snap(start), y, s, face, color, deco, c - start));
            }
        }

        // Cursor.
        let cursor = (t.cursor_visible && t.view_offset == 0 && t.cy >= hidden).then(|| {
            let cell = t.screen[t.cy].cells[t.cx.min(t.cols - 1)];
            (t.cx, t.cy - hidden, t.cursor_shape, cell)
        });
        let (rows, offset, history) = (t.rows, t.view_offset, t.scrollback.len());
        let top_line = t.scrolled_off + first;
        for &(line, col) in &self.link {
            if line >= top_line + hidden && line < top_line + rows {
                let y = oy + (line - top_line - hidden) as f64 * ch;
                fill(rect(snap(col), y + ch - 2.0, snap(col + 1) - snap(col), 1.0), a(th.accent, 1.0));
            }
        }
        let focused = self.focused;

        for (x, y, s, face, color, deco, cells) in texts {
            self.fonts.draw(&s, x, y, face, color);
            let width = cells as f64 * cw;
            if deco & term::UNDERLINE != 0 {
                fill(rect(x, y + ch - 2.0, width, 1.0), color);
            }
            if deco & term::STRIKE != 0 {
                fill(rect(x, y + (ch / 2.0).floor(), width, 1.0), color);
            }
        }

        if let Some((cx, cy, shape, cell)) = cursor {
            let wide = if cell.flags & term::WIDE != 0 { 2.0 } else { 1.0 };
            let (x, y) = (snap(cx), oy + cy as f64 * ch);
            let block = rect(x, y, cw * wide, ch);
            match shape {
                _ if !focused => outline(block, a(th.accent, 0.9)),
                3 | 4 => fill(rect(x, y + ch - 2.0, cw * wide, 2.0), a(th.accent, 1.0)),
                5 | 6 => fill(rect(x, y, 2.0, ch), a(th.accent, 1.0)),
                _ => {
                    gradient(block, a(th.accent, 0.95), a(th.accent2, 0.95), false);
                    if cell.ch != ' ' && cell.flags & term::WIDE_CONT == 0 {
                        self.fonts.draw(&cell.ch.to_string(), x, y, Face::Regular, rgb8(th.bg, 1.0));
                    }
                }
            }
        }

        // Scroll position marker.
        if offset > 0 {
            let total = (history + rows) as f64;
            let bar_h = (tht * rows as f64 / total).max(24.0);
            let top = (tht - bar_h) * (1.0 - offset as f64 / history as f64);
            fill(rect(tx + tw - 4.0, ty + top, 3.0, bar_h), a(th.accent, 0.7));
        }
    }

    fn draw_settings(&mut self) {
        let th = self.theme();
        let (w, h) = self.size;
        let (pw, ph) = (360.0, 322.0);
        let (px, py) = (((w - pw) / 2.0).floor(), ((h - ph) / 2.0).floor().max(0.0));
        let full = rect(0.0, 0.0, w, h);
        fill(full, (0.0, 0.05, 0.1, 0.28));
        self.hits.push((full, Hit::Backdrop));

        let panel = rect(px, py, pw, ph);
        fill(panel, a(th.base, 0.86));
        gradient(panel, (0.25, 0.70, 1.0, 0.20), (0.35, 0.90, 0.65, 0.10), false);
        gradient(rect(px, py, pw, 22.0), a(WHITE, 0.26), a(WHITE, 0.04), false);
        outline(panel, a(WHITE, 0.40));
        self.hits.push((panel, Hit::Panel));

        let ink = a(th.ink, 1.0);
        let soft = a(th.ink, 0.6);
        self.fonts.draw("Settings", px + 20.0, py + 14.0, Face::UiBold, ink);
        fill(rect(px + 20.0, py + 44.0, pw - 40.0, 1.0), a(th.ink, 0.14));

        let label_x = px + 20.0;
        let ctl_x = px + 150.0;
        let ctl_w = pw - 170.0;
        let row_y = |i: usize| py + 58.0 + i as f64 * 40.0;

        let s = self.settings.clone();
        let rows: [(&str, [(Hit, &str, bool); 2]); 2] = [
            ("Tabs", [(Hit::TabsTop, "Top", !s.tabs_left), (Hit::TabsLeft, "Left", s.tabs_left)]),
            ("Shade", [(Hit::Dark, "Dark", !s.light), (Hit::Light, "Light", s.light)]),
        ];
        for (i, (label, options)) in rows.into_iter().enumerate() {
            let y = row_y(i);
            self.fonts.draw(label, label_x, y + 5.0, Face::Ui, ink);
            let half = ctl_w / 2.0;
            for (k, (hit, text, on)) in options.into_iter().enumerate() {
                let r = rect(ctl_x + k as f64 * half, y, half, 26.0);
                if on {
                    gradient(r, a(th.accent, 0.85), a(th.accent2, 0.75), true);
                    gradient(rect(r.origin.x, y, half, 13.0), a(WHITE, 0.35), a(WHITE, 0.05), false);
                } else if self.hovered(hit) {
                    fill(r, a(WHITE, 0.10));
                }
                let tw = self.fonts.width(text, Face::Ui);
                let color = if on { rgb8(DARK.bg, 1.0) } else { soft };
                self.fonts.draw(text, r.origin.x + ((half - tw) / 2.0).floor(), y + 5.0, Face::Ui, color);
                self.hits.push((r, hit));
            }
            outline(rect(ctl_x, y, ctl_w, 26.0), a(th.ink, 0.28));
        }

        for (i, (label, hit, value)) in [("Tint", Hit::Tint, s.tint), ("Blur", Hit::Blur, s.blur)].into_iter().enumerate()
        {
            let y = row_y(i + 2);
            self.fonts.draw(label, label_x, y + 5.0, Face::Ui, ink);
            let track_w = ctl_w - 12.0;
            let knob = (ctl_x + 6.0 + value * track_w).floor();
            fill(rect(ctl_x + 6.0, y + 12.0, track_w, 2.0), a(th.ink, 0.22));
            gradient(rect(ctl_x + 6.0, y + 12.0, knob - ctl_x - 6.0, 2.0), a(th.accent, 1.0), a(th.accent2, 1.0), true);
            let k = rect(knob - 5.0, y + 4.0, 10.0, 18.0);
            fill(k, a(th.ink, 0.95));
            gradient(rect(k.origin.x, k.origin.y, 10.0, 9.0), a(WHITE, 0.5), a(WHITE, 0.0), false);
            self.hits.push((rect(ctl_x, y - 4.0, ctl_w, 34.0), hit));
        }

        let y = row_y(4);
        self.fonts.draw("Text size", label_x, y + 5.0, Face::Ui, ink);
        for (k, (hit, sign)) in [(Hit::FontMinus, "−"), (Hit::FontPlus, "+")].into_iter().enumerate() {
            let r = rect(ctl_x + k as f64 * (ctl_w - 34.0), y, 34.0, 26.0);
            if self.hovered(hit) {
                fill(r, a(WHITE, 0.12));
            }
            outline(r, a(th.ink, 0.28));
            let tw = self.fonts.width(sign, Face::Ui);
            self.fonts.draw(sign, r.origin.x + ((34.0 - tw) / 2.0).floor(), y + 5.0, Face::Ui, ink);
            self.hits.push((r, hit));
        }
        let size = format!("{} pt", s.font_size);
        let tw = self.fonts.width(&size, Face::Ui);
        self.fonts.draw(&size, ctl_x + ((ctl_w - tw) / 2.0).floor(), y + 5.0, Face::Ui, ink);

        let y = row_y(5);
        self.fonts.draw("Copy when selecting", label_x, y + 5.0, Face::Ui, ink);
        let r = rect(ctl_x + ctl_w - 18.0, y + 4.0, 18.0, 18.0);
        if s.copy_on_select {
            gradient(r, a(th.accent, 0.95), a(th.accent2, 0.9), false);
            gfx::line(r.origin.x + 4.0, y + 13.0, r.origin.x + 8.0, y + 17.0, 1.6, rgb8(DARK.bg, 1.0));
            gfx::line(r.origin.x + 8.0, y + 17.0, r.origin.x + 14.0, y + 8.0, 1.6, rgb8(DARK.bg, 1.0));
        }
        outline(r, a(th.ink, 0.4));
        self.hits.push((rect(ctl_x, y, ctl_w, 26.0), Hit::CopySel));

        self.fonts.draw("⌘T new tab    ⌘F find    ⌘⇧T reopen tab", label_x, py + ph - 28.0, Face::Ui, a(th.ink, 0.45));
    }
}
