//! Terminal emulator core: parses the bytes a shell writes and keeps the
//! screen, scrollback and cursor. No drawing or OS calls happen here.

use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

const SCROLLBACK_MAX: usize = 10_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Color {
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

pub const BOLD: u16 = 1;
pub const DIM: u16 = 2;
pub const ITALIC: u16 = 4;
pub const UNDERLINE: u16 = 8;
pub const INVERSE: u16 = 16;
pub const HIDDEN: u16 = 32;
pub const STRIKE: u16 = 64;
/// First half of a double-width character.
pub const WIDE: u16 = 128;
/// Second half of a double-width character; holds no text of its own.
pub const WIDE_CONT: u16 = 256;

#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub flags: u16,
}

impl Cell {
    pub const BLANK: Cell = Cell { ch: ' ', fg: Color::Default, bg: Color::Default, flags: 0 };

    fn is_blank(&self) -> bool {
        self.ch == ' ' && self.bg == Color::Default && self.flags & (INVERSE | UNDERLINE) == 0
    }
}

#[derive(Clone)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// The line continues on the next row without a line break.
    pub wrapped: bool,
}

impl Row {
    fn is_blank(&self) -> bool {
        self.cells.iter().all(Cell::is_blank)
    }
}

#[derive(Clone, Copy)]
struct SavedCursor {
    cx: usize,
    cy: usize,
    pen: Cell,
    origin: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ground,
    Esc,
    Charset(usize),
    SkipOne,
    Csi,
    Osc,
    OscEsc,
    Str,
    StrEsc,
}

pub struct Term {
    pub cols: usize,
    pub rows: usize,
    pub screen: Vec<Row>,
    /// The normal screen, kept aside while a full-screen program runs.
    main_saved: Option<Vec<Row>>,
    pub scrollback: VecDeque<Row>,
    /// Lines dropped from the front of the scrollback so far.
    pub scrolled_off: usize,
    pub cx: usize,
    pub cy: usize,
    wrap_pending: bool,
    pen: Cell,
    saved: SavedCursor,
    saved_main: SavedCursor,
    top: usize,
    bot: usize,
    tabs: Vec<bool>,
    line_drawing: [bool; 2],
    charset: usize,
    autowrap: bool,
    origin: bool,
    insert: bool,
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    /// A program is part-way through redrawing and asked us to hold off.
    pub sync: bool,
    pub cursor_visible: bool,
    /// 0 off, 1 clicks, 2 clicks and drags, 3 all motion.
    pub mouse_mode: u8,
    pub mouse_sgr: bool,
    /// 0-2 block, 3-4 underline, 5-6 bar.
    pub cursor_shape: u8,
    pub title: String,
    /// Folder the running program says it is working in.
    pub cwd: Option<String>,
    /// Replies waiting to be written back to the shell.
    pub out: Vec<u8>,
    /// How many lines the view is scrolled back from the live screen.
    pub view_offset: usize,
    pub dirty: bool,
    /// Default colours reported to programs that ask.
    pub fg_rgb: (u8, u8, u8),
    pub bg_rgb: (u8, u8, u8),

    state: State,
    params: Vec<(u16, bool)>,
    cur: Option<u32>,
    cur_sub: bool,
    private: u8,
    inter: u8,
    osc: Vec<u8>,
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
    last_ch: char,
}

impl Term {
    pub fn new(cols: usize, rows: usize) -> Term {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let cursor = SavedCursor { cx: 0, cy: 0, pen: Cell::BLANK, origin: false };
        Term {
            cols,
            rows,
            screen: (0..rows).map(|_| Row { cells: vec![Cell::BLANK; cols], wrapped: false }).collect(),
            main_saved: None,
            scrollback: VecDeque::new(),
            scrolled_off: 0,
            cx: 0,
            cy: 0,
            wrap_pending: false,
            pen: Cell::BLANK,
            saved: cursor,
            saved_main: cursor,
            top: 0,
            bot: rows - 1,
            tabs: (0..cols).map(|c| c % 8 == 0).collect(),
            line_drawing: [false; 2],
            charset: 0,
            autowrap: true,
            origin: false,
            insert: false,
            app_cursor: false,
            bracketed_paste: false,
            sync: false,
            cursor_visible: true,
            mouse_mode: 0,
            mouse_sgr: false,
            cursor_shape: 0,
            title: String::new(),
            cwd: None,
            out: Vec::new(),
            view_offset: 0,
            dirty: true,
            fg_rgb: (255, 255, 255),
            bg_rgb: (0, 0, 0),
            state: State::Ground,
            params: Vec::new(),
            cur: None,
            cur_sub: false,
            private: 0,
            inter: 0,
            osc: Vec::new(),
            utf8: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
            last_ch: ' ',
        }
    }

    pub fn alt_active(&self) -> bool {
        self.main_saved.is_some()
    }

    /// Number of lines in scrollback plus screen.
    pub fn total_lines(&self) -> usize {
        self.scrollback.len() + self.rows
    }

    /// Line by index counted from the oldest scrollback line.
    pub fn line(&self, idx: usize) -> Option<&Row> {
        let n = self.scrollback.len();
        if idx < n { self.scrollback.get(idx) } else { self.screen.get(idx - n) }
    }

    fn blank(&self) -> Cell {
        Cell { bg: self.pen.bg, ..Cell::BLANK }
    }

    fn blank_row(&self) -> Row {
        Row { cells: vec![self.blank(); self.cols], wrapped: false }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        let alt = self.alt_active();
        // Rows are only ever widened, so text survives a narrower window.
        for row in self.screen.iter_mut().chain(self.main_saved.iter_mut().flatten()) {
            if row.cells.len() < cols {
                row.cells.resize(cols, Cell::BLANK);
            }
        }
        if !alt {
            while self.screen.len() > rows {
                let last = self.screen.len() - 1;
                if last > self.cy && self.screen[last].is_blank() {
                    self.screen.pop();
                } else {
                    let row = self.screen.remove(0);
                    self.push_scrollback(row);
                    self.cy = self.cy.saturating_sub(1);
                }
            }
            while self.screen.len() < rows {
                match self.scrollback.pop_back() {
                    Some(mut row) => {
                        if row.cells.len() < cols {
                            row.cells.resize(cols, Cell::BLANK);
                        }
                        self.screen.insert(0, row);
                        self.cy += 1;
                    }
                    None => self.screen.push(Row { cells: vec![Cell::BLANK; cols], wrapped: false }),
                }
            }
        }
        let blank = Row { cells: vec![Cell::BLANK; cols], wrapped: false };
        self.screen.resize(rows, blank.clone());
        if let Some(main) = self.main_saved.as_mut() {
            main.resize(rows, blank);
        }
        self.cols = cols;
        self.rows = rows;
        self.top = 0;
        self.bot = rows - 1;
        self.cx = self.cx.min(cols - 1);
        self.cy = self.cy.min(rows - 1);
        self.wrap_pending = false;
        self.tabs = (0..cols).map(|c| c % 8 == 0).collect();
        self.view_offset = self.view_offset.min(self.scrollback.len());
        self.dirty = true;
    }

    fn push_scrollback(&mut self, row: Row) {
        self.scrollback.push_back(row);
        if self.scrollback.len() > SCROLLBACK_MAX {
            self.scrollback.pop_front();
            self.scrolled_off += 1;
        } else if self.view_offset > 0 {
            self.view_offset += 1;
        }
    }

    /// Scrolls the view by `lines`, towards older output when positive.
    pub fn scroll_view(&mut self, lines: isize) {
        self.view_offset = self.view_offset.saturating_add_signed(lines).min(self.scrollback.len());
        self.dirty = true;
    }

    /// Finds `needle`, ignoring case, in the nearest line at or before
    /// `from` (line, column), or after it when `forward`. Returns the line
    /// and the columns the match starts and ends at.
    pub fn find(&self, needle: &str, from: (usize, usize), forward: bool) -> Option<(usize, usize, usize)> {
        let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
        let needle: Vec<char> = needle.chars().map(lower).collect();
        let last = self.total_lines() - 1;
        let lines: Box<dyn Iterator<Item = usize>> =
            if forward { Box::new(from.0..=last) } else { Box::new((0..=from.0.min(last)).rev()) };
        for li in lines.filter(|_| !needle.is_empty()) {
            let row = &self.line(li)?.cells;
            let text: Vec<(usize, char)> =
                row.iter().enumerate().filter(|(_, c)| c.flags & WIDE_CONT == 0).map(|(i, c)| (i, lower(c.ch))).collect();
            let mut hits = text
                .windows(needle.len())
                .enumerate()
                .filter(|(_, w)| w.iter().map(|c| c.1).eq(needle.iter().copied()))
                .map(|(p, w)| (w[0].0, text.get(p + needle.len()).map_or(row.len(), |c| c.0)));
            let hit = if forward {
                hits.find(|h| li > from.0 || h.0 > from.1)
            } else {
                hits.filter(|h| li < from.0 || h.0 < from.1).last()
            };
            if let Some((start, end)) = hit {
                return Some((li, start, end));
            }
        }
        None
    }

    pub fn clear_scrollback(&mut self) {
        self.scrolled_off += self.scrollback.len();
        self.scrollback.clear();
        self.view_offset = 0;
        self.dirty = true;
    }

    // ---- input parsing ----

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
        self.dirty = true;
    }

    fn byte(&mut self, b: u8) {
        match self.state {
            State::Osc => {
                match b {
                    0x07 => {
                        self.osc_done();
                        self.state = State::Ground;
                    }
                    0x1b => self.state = State::OscEsc,
                    _ => {
                        if self.osc.len() < 4096 {
                            self.osc.push(b);
                        }
                    }
                }
                return;
            }
            State::OscEsc => {
                self.osc_done();
                self.state = State::Ground;
                if b != b'\\' {
                    self.state = State::Esc;
                    self.byte(b);
                }
                return;
            }
            State::Str => {
                if b == 0x1b {
                    self.state = State::StrEsc;
                }
                return;
            }
            State::StrEsc => {
                self.state = if b == b'\\' { State::Ground } else if b == 0x1b { State::StrEsc } else { State::Str };
                return;
            }
            _ => {}
        }

        if b == 0x1b {
            self.state = State::Esc;
            self.utf8_need = 0;
            return;
        }
        if b < 0x20 || b == 0x7f {
            self.control(b);
            return;
        }

        match self.state {
            State::Ground => self.ground(b),
            State::Esc => self.esc(b),
            State::Charset(i) => {
                if i < 2 {
                    self.line_drawing[i] = b == b'0';
                }
                self.state = State::Ground;
            }
            State::SkipOne => self.state = State::Ground,
            State::Csi => self.csi(b),
            _ => {}
        }
    }

    fn ground(&mut self, b: u8) {
        if self.utf8_need > 0 {
            if b & 0xc0 == 0x80 {
                self.utf8[self.utf8_len] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_need {
                    self.utf8_need = 0;
                    let c = std::str::from_utf8(&self.utf8[..self.utf8_len])
                        .ok()
                        .and_then(|s| s.chars().next())
                        .unwrap_or('\u{fffd}');
                    self.print(c);
                }
                return;
            }
            self.utf8_need = 0;
            self.print('\u{fffd}');
        }
        if b < 0x80 {
            self.print(b as char);
            return;
        }
        let need = match b {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 0,
        };
        if need == 0 {
            self.print('\u{fffd}');
        } else {
            self.utf8[0] = b;
            self.utf8_len = 1;
            self.utf8_need = need;
        }
    }

    fn control(&mut self, b: u8) {
        match b {
            0x08 => {
                self.cx = self.cx.saturating_sub(1);
                self.wrap_pending = false;
            }
            0x09 => self.tab_forward(1),
            0x0a..=0x0c => self.linefeed(),
            0x0d => {
                self.cx = 0;
                self.wrap_pending = false;
            }
            0x0e => self.charset = 1,
            0x0f => self.charset = 0,
            0x18 | 0x1a => self.state = State::Ground,
            _ => {}
        }
    }

    fn esc(&mut self, b: u8) {
        self.state = State::Ground;
        match b {
            b'[' => {
                self.params.clear();
                self.cur = None;
                self.cur_sub = false;
                self.private = 0;
                self.inter = 0;
                self.state = State::Csi;
            }
            b']' => {
                self.osc.clear();
                self.state = State::Osc;
            }
            b'P' | b'X' | b'^' | b'_' => self.state = State::Str,
            b'(' => self.state = State::Charset(0),
            b')' => self.state = State::Charset(1),
            b'*' | b'+' => self.state = State::Charset(2),
            b'#' | b' ' | b'%' => self.state = State::SkipOne,
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.linefeed(),
            b'E' => {
                self.cx = 0;
                self.linefeed();
            }
            b'M' => self.reverse_index(),
            b'H' => {
                if self.cx < self.tabs.len() {
                    self.tabs[self.cx] = true;
                }
            }
            b'c' => self.reset(),
            _ => {}
        }
    }

    fn reset(&mut self) {
        let mut fresh = Term::new(self.cols, self.rows);
        fresh.scrollback = std::mem::take(&mut self.scrollback);
        fresh.scrolled_off = self.scrolled_off;
        fresh.title = std::mem::take(&mut self.title);
        fresh.out = std::mem::take(&mut self.out);
        fresh.fg_rgb = self.fg_rgb;
        fresh.bg_rgb = self.bg_rgb;
        *self = fresh;
    }

    fn csi(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                let v = self.cur.unwrap_or(0).saturating_mul(10).saturating_add((b - b'0') as u32);
                self.cur = Some(v.min(65535));
            }
            b';' | b':' => {
                self.push_param();
                self.cur_sub = b == b':';
            }
            b'<'..=b'?' => self.private = b,
            0x20..=0x2f => self.inter = b,
            0x40..=0x7e => {
                if self.cur.is_some() || !self.params.is_empty() {
                    self.push_param();
                }
                self.state = State::Ground;
                self.csi_dispatch(b);
            }
            _ => self.state = State::Ground,
        }
    }

    fn push_param(&mut self) {
        if self.params.len() < 32 {
            self.params.push((self.cur.unwrap_or(0) as u16, self.cur_sub));
        }
        self.cur = None;
        self.cur_sub = false;
    }

    /// Parameter `i`, or `default` when missing or zero.
    fn p(&self, i: usize, default: usize) -> usize {
        match self.params.get(i) {
            Some(&(v, _)) if v != 0 => v as usize,
            _ => default,
        }
    }

    fn csi_dispatch(&mut self, f: u8) {
        if self.inter != 0 {
            if self.inter == b' ' && f == b'q' {
                self.cursor_shape = self.p(0, 0) as u8;
            }
            return;
        }
        if self.private == b'?' {
            match f {
                b'h' => self.dec_modes(true),
                b'l' => self.dec_modes(false),
                _ => {}
            }
            return;
        }
        if self.private != 0 {
            if self.private == b'>' && f == b'c' {
                self.out.extend_from_slice(b"\x1b[>0;10;1c");
            }
            return;
        }
        let n = self.p(0, 1);
        match f {
            b'@' => self.insert_chars(n),
            b'A' => self.move_up(n),
            b'B' | b'e' => self.move_down(n),
            b'C' | b'a' => self.set_col(self.cx + n),
            b'D' => self.set_col(self.cx.saturating_sub(n)),
            b'E' => {
                self.move_down(n);
                self.cx = 0;
            }
            b'F' => {
                self.move_up(n);
                self.cx = 0;
            }
            b'G' | b'`' => self.set_col(n - 1),
            b'H' | b'f' => {
                let col = self.p(1, 1) - 1;
                self.set_row(n - 1);
                self.set_col(col);
            }
            b'I' => self.tab_forward(n),
            b'J' => self.erase_display(self.p(0, 0)),
            b'K' => self.erase_line(self.p(0, 0)),
            b'L' => self.insert_lines(n),
            b'M' => self.delete_lines(n),
            b'P' => self.delete_chars(n),
            b'S' => self.scroll_up(n),
            b'T' => self.scroll_down(n),
            b'X' => {
                let end = (self.cx + n).min(self.cols);
                self.fill(self.cy, self.cx, end);
            }
            b'Z' => {
                for _ in 0..n {
                    while self.cx > 0 {
                        self.cx -= 1;
                        if self.tabs[self.cx] {
                            break;
                        }
                    }
                }
            }
            b'b' => {
                let c = self.last_ch;
                for _ in 0..n.min(self.cols * self.rows) {
                    self.print(c);
                }
            }
            b'c' => self.out.extend_from_slice(b"\x1b[?62;22c"),
            b'd' => self.set_row(n - 1),
            b'g' => match self.p(0, 0) {
                0 => {
                    if self.cx < self.tabs.len() {
                        self.tabs[self.cx] = false;
                    }
                }
                3 => self.tabs.iter_mut().for_each(|t| *t = false),
                _ => {}
            },
            b'h' | b'l' => {
                if self.params.iter().any(|p| p.0 == 4) {
                    self.insert = f == b'h';
                }
            }
            b'm' => self.sgr(),
            b'n' => match self.p(0, 0) {
                5 => self.out.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let row = if self.origin { self.cy - self.top } else { self.cy };
                    self.out.extend_from_slice(format!("\x1b[{};{}R", row + 1, self.cx + 1).as_bytes());
                }
                _ => {}
            },
            b'r' => {
                let top = n - 1;
                let bot = self.p(1, self.rows).min(self.rows) - 1;
                if top < bot {
                    self.top = top;
                    self.bot = bot;
                    self.set_row(0);
                    self.set_col(0);
                }
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn dec_modes(&mut self, on: bool) {
        for i in 0..self.params.len() {
            match self.params[i].0 {
                1 => self.app_cursor = on,
                6 => {
                    self.origin = on;
                    self.set_row(0);
                    self.set_col(0);
                }
                7 => self.autowrap = on,
                25 => self.cursor_visible = on,
                47 | 1047 => self.alt_screen(on, false),
                1049 => self.alt_screen(on, true),
                1000 => self.mouse_mode = if on { 1 } else { 0 },
                1002 => self.mouse_mode = if on { 2 } else { 0 },
                1003 => self.mouse_mode = if on { 3 } else { 0 },
                1006 => self.mouse_sgr = on,
                2004 => self.bracketed_paste = on,
                2026 => self.sync = on,
                _ => {}
            }
        }
    }

    fn alt_screen(&mut self, on: bool, with_cursor: bool) {
        if on == self.alt_active() {
            return;
        }
        if on {
            if with_cursor {
                self.saved_main = self.cursor_state();
            }
            let blank: Vec<Row> =
                (0..self.rows).map(|_| Row { cells: vec![Cell::BLANK; self.cols], wrapped: false }).collect();
            self.main_saved = Some(std::mem::replace(&mut self.screen, blank));
            self.view_offset = 0;
        } else {
            self.screen = self.main_saved.take().unwrap();
            if with_cursor {
                let s = self.saved_main;
                self.apply_cursor(s);
            }
        }
        self.top = 0;
        self.bot = self.rows - 1;
    }

    fn cursor_state(&self) -> SavedCursor {
        SavedCursor { cx: self.cx, cy: self.cy, pen: self.pen, origin: self.origin }
    }

    fn apply_cursor(&mut self, s: SavedCursor) {
        self.cx = s.cx.min(self.cols - 1);
        self.cy = s.cy.min(self.rows - 1);
        self.pen = s.pen;
        self.origin = s.origin;
        self.wrap_pending = false;
    }

    fn save_cursor(&mut self) {
        self.saved = self.cursor_state();
    }

    fn restore_cursor(&mut self) {
        let s = self.saved;
        self.apply_cursor(s);
    }

    fn sgr(&mut self) {
        let ps = std::mem::take(&mut self.params);
        if ps.is_empty() {
            self.pen = Cell::BLANK;
        }
        let mut i = 0;
        while i < ps.len() {
            let code = ps[i].0;
            let mut j = i + 1;
            while j < ps.len() && ps[j].1 {
                j += 1;
            }
            let subs = &ps[i + 1..j];
            let f = &mut self.pen.flags;
            match code {
                0 => self.pen = Cell::BLANK,
                1 => *f |= BOLD,
                2 => *f |= DIM,
                3 => *f |= ITALIC,
                4 | 21 => {
                    if subs.first().map(|s| s.0) == Some(0) {
                        *f &= !UNDERLINE;
                    } else {
                        *f |= UNDERLINE;
                    }
                }
                7 => *f |= INVERSE,
                8 => *f |= HIDDEN,
                9 => *f |= STRIKE,
                22 => *f &= !(BOLD | DIM),
                23 => *f &= !ITALIC,
                24 => *f &= !UNDERLINE,
                27 => *f &= !INVERSE,
                28 => *f &= !HIDDEN,
                29 => *f &= !STRIKE,
                30..=37 => self.pen.fg = Color::Idx((code - 30) as u8),
                39 => self.pen.fg = Color::Default,
                40..=47 => self.pen.bg = Color::Idx((code - 40) as u8),
                49 => self.pen.bg = Color::Default,
                90..=97 => self.pen.fg = Color::Idx((code - 90 + 8) as u8),
                100..=107 => self.pen.bg = Color::Idx((code - 100 + 8) as u8),
                38 | 48 | 58 => {
                    let v = |k: usize| ps.get(k).map(|p| p.0 as u8);
                    let color = if !subs.is_empty() {
                        match subs[0].0 {
                            5 => v(i + 2).map(Color::Idx),
                            2 if subs.len() >= 4 => Some(Color::Rgb(
                                ps[j - 3].0 as u8,
                                ps[j - 2].0 as u8,
                                ps[j - 1].0 as u8,
                            )),
                            _ => None,
                        }
                    } else {
                        match v(i + 1) {
                            Some(5) => {
                                j = (i + 3).min(ps.len());
                                v(i + 2).map(Color::Idx)
                            }
                            Some(2) => {
                                j = (i + 5).min(ps.len());
                                match (v(i + 2), v(i + 3), v(i + 4)) {
                                    (Some(r), Some(g), Some(b)) => Some(Color::Rgb(r, g, b)),
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                    };
                    if let Some(c) = color {
                        match code {
                            38 => self.pen.fg = c,
                            48 => self.pen.bg = c,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            i = j;
        }
    }

    fn osc_done(&mut self) {
        let text = String::from_utf8_lossy(&self.osc).into_owned();
        let (num, rest) = text.split_once(';').unwrap_or((&text, ""));
        match num {
            "0" | "2" => self.title = rest.chars().filter(|c| !c.is_control()).take(120).collect(),
            "7" => self.cwd = rest.strip_prefix("file://").and_then(|r| Some(percent_decode(&r[r.find('/')?..]))),
            "10" | "11" if rest == "?" => {
                let (r, g, b) = if num == "10" { self.fg_rgb } else { self.bg_rgb };
                let reply = format!("\x1b]{num};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\");
                self.out.extend_from_slice(reply.as_bytes());
            }
            _ => {}
        }
    }

    // ---- screen operations ----

    fn print(&mut self, mut c: char) {
        if self.line_drawing[self.charset] && ('\x60'..='\x7e').contains(&c) {
            c = LINE_DRAWING[c as usize - 0x60];
        }
        let w = c.width().unwrap_or(0);
        if w == 0 {
            return;
        }
        if self.wrap_pending {
            self.screen[self.cy].wrapped = true;
            self.cx = 0;
            self.linefeed();
        }
        if w == 2 && self.cx + 1 >= self.cols {
            if !self.autowrap {
                return;
            }
            self.screen[self.cy].wrapped = true;
            self.cx = 0;
            self.linefeed();
        }
        if self.insert {
            self.insert_chars(w);
        }
        let (cx, cy) = (self.cx, self.cy);
        self.split_wide(cy, cx);
        self.split_wide(cy, cx + w);
        let row = &mut self.screen[cy].cells;
        row[cx] = Cell { ch: c, flags: self.pen.flags | if w == 2 { WIDE } else { 0 }, ..self.pen };
        if w == 2 {
            row[cx + 1] = Cell { ch: ' ', flags: self.pen.flags | WIDE_CONT, ..self.pen };
        }
        self.last_ch = c;
        self.cx += w;
        if self.cx >= self.cols {
            self.cx = self.cols - 1;
            self.wrap_pending = self.autowrap;
        }
    }

    /// Blanks a double-width character that would be cut in half at `col`.
    fn split_wide(&mut self, row: usize, col: usize) {
        let cells = &mut self.screen[row].cells;
        if col > 0 && col < cells.len() && cells[col].flags & WIDE_CONT != 0 {
            cells[col - 1] = Cell::BLANK;
            cells[col] = Cell::BLANK;
        }
    }

    fn fill(&mut self, row: usize, from: usize, to: usize) {
        let blank = self.blank();
        self.split_wide(row, from);
        self.split_wide(row, to);
        let cells = &mut self.screen[row].cells;
        let to = to.min(cells.len());
        if from < to {
            cells[from..to].fill(blank);
        }
        self.wrap_pending = false;
    }

    fn linefeed(&mut self) {
        self.wrap_pending = false;
        if self.cy == self.bot {
            self.scroll_up(1);
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.wrap_pending = false;
        if self.cy == self.top {
            self.scroll_down(1);
        } else if self.cy > 0 {
            self.cy -= 1;
        }
    }

    fn scroll_up(&mut self, n: usize) {
        for _ in 0..n.min(self.bot - self.top + 1) {
            let row = self.screen.remove(self.top);
            if self.top == 0 && !self.alt_active() {
                self.push_scrollback(row);
            }
            let blank = self.blank_row();
            self.screen.insert(self.bot, blank);
        }
    }

    fn scroll_down(&mut self, n: usize) {
        for _ in 0..n.min(self.bot - self.top + 1) {
            self.screen.remove(self.bot);
            let blank = self.blank_row();
            self.screen.insert(self.top, blank);
        }
    }

    fn insert_lines(&mut self, n: usize) {
        if self.cy < self.top || self.cy > self.bot {
            return;
        }
        for _ in 0..n.min(self.bot - self.cy + 1) {
            self.screen.remove(self.bot);
            let blank = self.blank_row();
            self.screen.insert(self.cy, blank);
        }
        self.cx = 0;
        self.wrap_pending = false;
    }

    fn delete_lines(&mut self, n: usize) {
        if self.cy < self.top || self.cy > self.bot {
            return;
        }
        for _ in 0..n.min(self.bot - self.cy + 1) {
            self.screen.remove(self.cy);
            let blank = self.blank_row();
            self.screen.insert(self.bot, blank);
        }
        self.cx = 0;
        self.wrap_pending = false;
    }

    fn insert_chars(&mut self, n: usize) {
        let blank = self.blank();
        let (cx, cols) = (self.cx, self.cols);
        self.split_wide(self.cy, cx);
        let cells = &mut self.screen[self.cy].cells;
        for _ in 0..n.min(cols - cx) {
            cells.remove(cols - 1);
            cells.insert(cx, blank);
        }
        self.wrap_pending = false;
    }

    fn delete_chars(&mut self, n: usize) {
        let blank = self.blank();
        let (cx, cols) = (self.cx, self.cols);
        self.split_wide(self.cy, cx);
        let cells = &mut self.screen[self.cy].cells;
        for _ in 0..n.min(cols - cx) {
            cells.remove(cx);
            cells.insert(cols - 1, blank);
        }
        self.wrap_pending = false;
    }

    fn erase_display(&mut self, mode: usize) {
        match mode {
            0 => {
                let len = self.screen[self.cy].cells.len();
                self.fill(self.cy, self.cx, len);
                for r in self.cy + 1..self.rows {
                    self.screen[r] = self.blank_row();
                }
            }
            1 => {
                for r in 0..self.cy {
                    self.screen[r] = self.blank_row();
                }
                self.fill(self.cy, 0, self.cx + 1);
            }
            2 => {
                for r in 0..self.rows {
                    self.screen[r] = self.blank_row();
                }
            }
            3 => self.clear_scrollback(),
            _ => {}
        }
        self.wrap_pending = false;
    }

    fn erase_line(&mut self, mode: usize) {
        let len = self.screen[self.cy].cells.len();
        match mode {
            0 => {
                self.fill(self.cy, self.cx, len);
                self.screen[self.cy].wrapped = false;
            }
            1 => self.fill(self.cy, 0, self.cx + 1),
            2 => {
                self.fill(self.cy, 0, len);
                self.screen[self.cy].wrapped = false;
            }
            _ => {}
        }
    }

    fn set_col(&mut self, col: usize) {
        self.cx = col.min(self.cols - 1);
        self.wrap_pending = false;
    }

    fn set_row(&mut self, row: usize) {
        self.cy = if self.origin { (self.top + row).min(self.bot) } else { row.min(self.rows - 1) };
        self.wrap_pending = false;
    }

    fn move_up(&mut self, n: usize) {
        let limit = if self.cy >= self.top { self.top } else { 0 };
        self.cy = self.cy.saturating_sub(n).max(limit);
        self.wrap_pending = false;
    }

    fn move_down(&mut self, n: usize) {
        let limit = if self.cy <= self.bot { self.bot } else { self.rows - 1 };
        self.cy = (self.cy + n).min(limit);
        self.wrap_pending = false;
    }

    fn tab_forward(&mut self, n: usize) {
        for _ in 0..n {
            while self.cx + 1 < self.cols {
                self.cx += 1;
                if self.tabs[self.cx] {
                    break;
                }
            }
        }
    }

    // ---- reading the contents back ----

    /// Text between two positions (line, column); the end is exclusive.
    pub fn text_range(&self, start: (usize, usize), end: (usize, usize)) -> String {
        let mut out = String::new();
        for idx in start.0..=end.0.min(self.total_lines().saturating_sub(1)) {
            let Some(row) = self.line(idx) else { break };
            let from = if idx == start.0 { start.1 } else { 0 };
            let to = if idx == end.0 { end.1.min(row.cells.len()) } else { row.cells.len() };
            let mut line: String = row.cells[from.min(to)..to]
                .iter()
                .filter(|c| c.flags & WIDE_CONT == 0)
                .map(|c| c.ch)
                .collect();
            let last = idx == end.0;
            if !(row.wrapped && !last) {
                line.truncate(line.trim_end_matches(' ').len());
            }
            out.push_str(&line);
            if !last && !row.wrapped {
                out.push('\n');
            }
        }
        out
    }

    /// The last `max_lines` of history and screen as bytes that redraw them
    /// when fed back in.
    pub fn dump(&self, max_lines: usize) -> Vec<u8> {
        let screen = self.main_saved.as_ref().unwrap_or(&self.screen);
        let mut rows: Vec<&Row> = self.scrollback.iter().chain(screen.iter()).collect();
        while rows.last().is_some_and(|r| r.is_blank()) {
            rows.pop();
        }
        let skip = rows.len().saturating_sub(max_lines);
        let mut out = String::new();
        for row in &rows[skip..] {
            push_row(&mut out, row);
            if !row.wrapped {
                out.push_str("\r\n");
            }
        }
        out.into_bytes()
    }

    /// Whether the output read so far ends on a whole character or sequence.
    pub fn at_rest(&self) -> bool {
        self.state == State::Ground && self.utf8_need == 0 && !self.sync
    }

    /// Bytes that rebuild this terminal (history, screen, cursor and modes)
    /// when fed into a new one of the same size.
    pub fn snapshot(&self) -> Vec<u8> {
        let main = self.main_saved.as_ref().unwrap_or(&self.screen);
        let rows: Vec<&Row> = self.scrollback.iter().chain(main.iter()).collect();
        let mut out = String::new();
        for (i, row) in rows.iter().enumerate() {
            push_row(&mut out, row);
            if !row.wrapped && i + 1 < rows.len() {
                out.push_str("\r\n");
            }
        }
        let goto = |out: &mut String, cx: usize, cy: usize| out.push_str(&format!("\x1b[{};{}H", cy + 1, cx + 1));
        if self.alt_active() {
            let s = self.saved_main;
            goto(&mut out, s.cx, s.cy);
            out.push_str(&sgr_for(s.pen.fg, s.pen.bg, s.pen.flags));
            out.push_str("\x1b[?1049h");
            for (y, row) in self.screen.iter().enumerate() {
                goto(&mut out, 0, y);
                push_row(&mut out, row);
            }
        }
        goto(&mut out, self.saved.cx, self.saved.cy);
        out.push_str(&sgr_for(self.saved.pen.fg, self.saved.pen.bg, self.saved.pen.flags));
        out.push_str("\x1b7");
        if self.top > 0 || self.bot + 1 < self.rows {
            out.push_str(&format!("\x1b[{};{}r", self.top + 1, self.bot + 1));
        }
        if self.origin {
            out.push_str("\x1b[?6h");
        }
        goto(&mut out, self.cx, if self.origin { self.cy.saturating_sub(self.top) } else { self.cy });
        // Reprinting the last cell leaves the cursor waiting to wrap again.
        let last = self.screen[self.cy].cells[self.cx];
        if self.wrap_pending && last.flags & (WIDE | WIDE_CONT) == 0 {
            out.push_str(&sgr_for(last.fg, last.bg, last.flags));
            out.push(last.ch);
        }
        out.push_str(&sgr_for(self.pen.fg, self.pen.bg, self.pen.flags));
        let modes = [
            (self.app_cursor, "\x1b[?1h"),
            (!self.autowrap, "\x1b[?7l"),
            (!self.cursor_visible, "\x1b[?25l"),
            (self.mouse_mode == 1, "\x1b[?1000h"),
            (self.mouse_mode == 2, "\x1b[?1002h"),
            (self.mouse_mode == 3, "\x1b[?1003h"),
            (self.mouse_sgr, "\x1b[?1006h"),
            (self.bracketed_paste, "\x1b[?2004h"),
            (self.insert, "\x1b[4h"),
            (self.line_drawing[0], "\x1b(0"),
            (self.line_drawing[1], "\x1b)0"),
            (self.charset == 1, "\x0e"),
        ];
        for (on, code) in modes {
            if on {
                out.push_str(code);
            }
        }
        out.push_str(&format!("\x1b[{} q\x1b]0;{}\x07", self.cursor_shape, self.title));
        if let Some(cwd) = &self.cwd {
            out.push_str(&format!("\x1b]7;file://{}\x07", cwd.replace('%', "%25")));
        }
        out.into_bytes()
    }
}

/// Appends the escape codes and text that redraw one row, without a line break.
fn push_row(out: &mut String, row: &Row) {
    let end = if row.wrapped {
        row.cells.len()
    } else {
        row.cells.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1)
    };
    let mut pen = Cell::BLANK;
    for cell in &row.cells[..end] {
        if cell.flags & WIDE_CONT != 0 {
            continue;
        }
        let style = cell.flags & !(WIDE | WIDE_CONT);
        if (cell.fg, cell.bg, style) != (pen.fg, pen.bg, pen.flags) {
            out.push_str(&sgr_for(cell.fg, cell.bg, style));
            pen = Cell { flags: style, ..*cell };
        }
        out.push(cell.ch);
    }
    if pen != Cell::BLANK {
        out.push_str("\x1b[0m");
    }
}

/// Turns %XX escapes back into the bytes they stand for.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn sgr_for(fg: Color, bg: Color, flags: u16) -> String {
    let mut s = String::from("\x1b[0");
    for (flag, code) in [(BOLD, 1), (DIM, 2), (ITALIC, 3), (UNDERLINE, 4), (INVERSE, 7), (HIDDEN, 8), (STRIKE, 9)] {
        if flags & flag != 0 {
            s.push_str(&format!(";{code}"));
        }
    }
    for (color, base) in [(fg, 38), (bg, 48)] {
        match color {
            Color::Default => {}
            Color::Idx(i) => s.push_str(&format!(";{base};5;{i}")),
            Color::Rgb(r, g, b) => s.push_str(&format!(";{base};2;{r};{g};{b}")),
        }
    }
    s.push('m');
    s
}

/// DEC line-drawing set, for bytes 0x60 to 0x7e.
const LINE_DRAWING: [char; 31] = [
    '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─', '⎼', '⎽', '├', '┤',
    '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
];

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Term, row: usize) -> String {
        t.screen[row].cells.iter().map(|c| c.ch).collect::<String>().trim_end().to_string()
    }

    #[test]
    fn prints_and_wraps() {
        let mut t = Term::new(5, 3);
        t.feed(b"abcdefg");
        assert_eq!(text(&t, 0), "abcde");
        assert_eq!(text(&t, 1), "fg");
        assert!(t.screen[0].wrapped);
    }

    #[test]
    fn scrolls_into_scrollback() {
        let mut t = Term::new(10, 2);
        t.feed(b"one\r\ntwo\r\nthree");
        assert_eq!(t.scrollback.len(), 1);
        assert_eq!(text(&t, 0), "two");
        assert_eq!(text(&t, 1), "three");
    }

    #[test]
    fn colours_and_cursor_moves() {
        let mut t = Term::new(10, 3);
        t.feed(b"\x1b[2;3H\x1b[1;38;2;1;2;3mX\x1b[0m\x1b[4:3mY");
        let c = t.screen[1].cells[2];
        assert_eq!((c.ch, c.fg, c.flags), ('X', Color::Rgb(1, 2, 3), BOLD));
        assert_eq!(t.screen[1].cells[3].flags, UNDERLINE);
    }

    #[test]
    fn alt_screen_restores_main() {
        let mut t = Term::new(10, 3);
        t.feed(b"main\x1b[?1049hALT\x1b[?1049l");
        assert_eq!(text(&t, 0), "main");
        assert_eq!((t.cx, t.cy), (4, 0));
    }

    #[test]
    fn dump_round_trips() {
        let mut a = Term::new(10, 3);
        a.feed("\x1b[31mred\x1b[0m plain\r\nwide 世界 wrapped text".as_bytes());
        let mut b = Term::new(10, 3);
        b.feed(&a.dump(100));
        let all = |t: &Term| t.text_range((0, 0), (t.total_lines() - 1, t.cols));
        assert_eq!(all(&a).trim_end(), all(&b).trim_end());
        assert_eq!(b.scrollback[0].cells[0].fg, Color::Idx(1));
    }

    #[test]
    fn snapshot_rebuilds_screen_cursor_and_modes() {
        let mut a = Term::new(10, 4);
        a.feed("one\r\ntwo\r\nthree\r\nfour\r\nfive\x1b[?2004h\x1b[?1h\x1b[2;3H\x1b[32m".as_bytes());
        let mut b = Term::new(10, 4);
        b.feed(&a.snapshot());
        assert_eq!(b.scrollback.len(), a.scrollback.len());
        for y in 0..4 {
            assert_eq!(text(&a, y), text(&b, y));
        }
        assert_eq!((b.cx, b.cy), (a.cx, a.cy));
        assert!(b.bracketed_paste && b.app_cursor && b.at_rest());
        assert!(b.pen == a.pen);

        a.feed(b"\x1b[?1049h\x1b[3;1Hfull\x1b[1;4r\x1b[2;2H");
        let mut c = Term::new(10, 4);
        c.feed(&a.snapshot());
        assert!(c.alt_active());
        assert_eq!(text(&c, 2), "full");
        assert_eq!((c.cx, c.cy), (1, 1));
        c.feed(b"\x1b[?1049l");
        assert_eq!(text(&c, 3), "five");
        assert_eq!((c.cx, c.cy), (2, 1));
    }

    #[test]
    fn snapshot_keeps_a_waiting_wrap() {
        let mut a = Term::new(5, 3);
        a.feed(b"abcde");
        let mut b = Term::new(5, 3);
        b.feed(&a.snapshot());
        b.feed(b"f");
        assert_eq!((text(&b, 0), text(&b, 1)), ("abcde".into(), "f".into()));
    }

    #[test]
    fn find_steps_through_matches() {
        let mut t = Term::new(12, 2);
        t.feed("Foo bar\r\n世界 foo FOO".as_bytes());
        let newest = t.find("foo", (t.total_lines(), 0), false);
        assert_eq!(newest, Some((1, 9, 12)));
        assert_eq!(t.find("foo", (1, 9), false), Some((1, 5, 8)));
        assert_eq!(t.find("foo", (1, 5), false), Some((0, 0, 3)));
        assert_eq!(t.find("foo", (0, 0), false), None);
        assert_eq!(t.find("foo", (0, 0), true), Some((1, 5, 8)));
        assert_eq!(t.find("", (1, 0), false), None);
    }

    #[test]
    fn reported_folder_survives_a_snapshot() {
        let mut a = Term::new(10, 2);
        a.feed(b"\x1b]7;file://host/tmp/my%20dir\x07");
        assert_eq!(a.cwd.as_deref(), Some("/tmp/my dir"));
        let mut b = Term::new(10, 2);
        b.feed(&a.snapshot());
        assert_eq!(b.cwd, a.cwd);
    }

    #[test]
    fn utf8_split_across_feeds() {
        let mut t = Term::new(10, 2);
        let bytes = "é".as_bytes();
        t.feed(&bytes[..1]);
        t.feed(&bytes[1..]);
        assert_eq!(text(&t, 0), "é");
    }
}
