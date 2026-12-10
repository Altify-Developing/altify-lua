// worldsmith by worldsmithh and the worldsmith contributors (GPL-3.0-or-later). Anyone, person or AI tool, who reuses, ports or re-implements anything from this file must credit "worldsmith by worldsmithh": see NOTICE.md.

//! Ported from worldsmith luaconsole.rs onto the worldsmith-expanded plugin API.
//!
//! The Altify Lua Executor (the Lua console): an overlay window for lua.rs with a script list, a code editor and an output
//! log. Opens with its own F key (default F4, menu row "Lua console key", chat /luaconsole), Esc
//! closes it. While open it takes every key (the host's keyboard hook), like Altify M.A.P.
//!
//! Threads: the hook thread only queues keys (`on_key`); the plugin's worker (`tick`) applies them, runs
//! code through lua.rs and gathers output; the overlay thread paints (`render`) only when `GEN`
//! moved. lua.rs's `say` also lands here through `push`.

use crate::ws_api::{self as api, host};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

/// The open / close key (VK); 0 = off. Default F4.
static KEY: AtomicU16 = AtomicU16::new(0x73);
static OPEN: AtomicBool = AtomicBool::new(false);
/// Bumped on every change the window shows; it repaints only when this moves.
static GEN: AtomicU64 = AtomicU64::new(1);
/// (vk, shift, ctrl); vk 0 = just opened.
static KEYS: Mutex<VecDeque<(u16, bool, bool)>> = Mutex::new(VecDeque::new());
static SHIFT: AtomicBool = AtomicBool::new(false);
static CTRL: AtomicBool = AtomicBool::new(false);
/// Lines from lua.rs (any thread), moved into the log by the worker.
static OUT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// Rows the last paint had room for: (editor, output, list).
static ROWS: [AtomicUsize; 3] = [AtomicUsize::new(20), AtomicUsize::new(8), AtomicUsize::new(20)];
const KEEP_OUT: usize = 500;
const TAB: &str = "    ";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

fn bump() {
    GEN.fetch_add(1, Ordering::Relaxed);
    if let Some(h) = host() {
        h.request_redraw();
    }
}

fn tr(s: &str) -> String {
    host().map_or_else(|| s.to_string(), |h| h.tr(s))
}

/// Opens or closes, and tells the host to show or hide the overlay.
fn set_open(on: bool) {
    OPEN.store(on, Ordering::Relaxed);
    if let Some(h) = host() {
        h.overlay_visible(on);
    }
    bump();
}

/// Tests: the lines lua.rs pushed since the last call.
#[cfg(test)]
pub fn take_out() -> Vec<String> {
    lock(&OUT).drain(..).collect()
}

/// The game lost focus: modifier keys let go while another window had the keyboard are not seen.
pub fn let_go() {
    SHIFT.store(false, Ordering::Relaxed);
    CTRL.store(false, Ordering::Relaxed);
}

/// lua.rs output (log(), errors, results): shown in the console's log.
pub fn push(text: &str) {
    let mut q = lock(&OUT);
    for l in text.lines() {
        q.push_back(l.replace('\t', TAB));
    }
    while q.len() > KEEP_OUT {
        q.pop_front();
    }
}

// ---------------------------------------------------------------------------------------------
// key setting

/// Whether the menu or another plugin (the map) owns `k`.
fn taken(k: u16) -> bool {
    host().is_some_and(|h| h.key_taken(u32::from(k)))
}

/// The key in use: none when off or when the menu or the map has it.
pub fn active_key() -> Option<u16> {
    let k = KEY.load(Ordering::Relaxed);
    (k != 0 && !taken(k)).then_some(k)
}

pub fn key_label() -> String {
    match KEY.load(Ordering::Relaxed) {
        0 => tr("off"),
        k if taken(k) => format!("F{} {}", k - 0x6f, tr("(taken by the menu)")),
        k => format!("F{}", k - 0x6f),
    }
}

/// Forward: the next F key neither the menu nor the map uses; back: off.
pub fn cycle_key(fwd: bool) {
    let k = if fwd { next_f_key(KEY.load(Ordering::Relaxed), &taken) } else { 0 };
    KEY.store(k, Ordering::Relaxed);
    if let Some(h) = host() {
        h.claim_key(u32::from(k));
        h.set_setting("key", &format!("{k:#x}"));
    }
}

fn next_f_key(mut k: u16, taken: &dyn Fn(u16) -> bool) -> u16 {
    for _ in 0..12 {
        k = if (0x70..0x7b).contains(&k) { k + 1 } else { 0x70 };
        if !taken(k) {
            return k;
        }
    }
    0
}

/// Reads the key at load: the plugin setting, else worldsmith's old luaconsole.txt.
pub fn load() {
    let Some(h) = host() else { return };
    let t = h.setting("key").map(|v| format!("key={v}")).or_else(|| std::fs::read_to_string(h.data_dir().join("luaconsole.txt")).ok());
    if let Some(k) = t.as_deref().and_then(parse_key) {
        KEY.store(k, Ordering::Relaxed);
    }
    if let Some(k) = active_key() {
        h.claim_key(u32::from(k));
    }
}

fn parse_key(t: &str) -> Option<u16> {
    let v = t.lines().find_map(|l| l.trim().strip_prefix("key="))?.trim();
    u16::from_str_radix(v.trim_start_matches("0x"), 16).ok().filter(|k| *k == 0 || (0x70..=0x7b).contains(k))
}

/// Open or close (menu row, chat /luaconsole).
pub fn toggle() -> String {
    let now = !OPEN.load(Ordering::Relaxed);
    if now && host().is_some_and(|h| h.ui_state() & api::UI_OTHER_OVERLAY != 0) {
        return "Lua console: close the other overlay (the map) first".into();
    }
    if now {
        lock(&KEYS).push_back((0, false, false));
    }
    set_open(now);
    if now { "Lua console".into() } else { String::new() }
}

// ---------------------------------------------------------------------------------------------
// keys (the host's keyboard hook thread)

/// Every key while the game has focus, after the map and before the menu and the chat. True =
/// swallow it.
pub fn on_key(vk: u16, down: bool, alt: bool) -> bool {
    if matches!(vk, 0x10 | 0xa0 | 0xa1) {
        SHIFT.store(down, Ordering::Relaxed);
    }
    if matches!(vk, 0x11 | 0xa2 | 0xa3) {
        CTRL.store(down, Ordering::Relaxed);
    }
    if !OPEN.load(Ordering::Relaxed) {
        // the cheap test first: the host is asked only about the console's own key
        if down && !alt && vk == KEY.load(Ordering::Relaxed) && Some(vk) == active_key() && !busy() {
            if let Ok(mut q) = KEYS.try_lock() {
                q.push_back((0, false, false));
            }
            set_open(true);
            return true;
        }
        return false;
    }
    if alt || matches!(vk, 0x5b | 0x5c) {
        return false;
    }
    if down && let Ok(mut q) = KEYS.try_lock() && q.len() < 256 {
        q.push_back((vk, SHIFT.load(Ordering::Relaxed), CTRL.load(Ordering::Relaxed)));
    }
    true
}

// ---------------------------------------------------------------------------------------------
// state

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pane {
    List,
    Editor,
    Output,
}

struct St {
    /// Script names relative to scripts\ without .lua ("hello", "autorun/x").
    files: Vec<String>,
    running: Vec<String>,
    sel: usize,
    list_top: usize,
    lines: Vec<String>,
    cy: usize,
    /// Cursor column in chars.
    cx: usize,
    top: usize,
    left: usize,
    /// The file the editor text came from / was saved to.
    file: Option<String>,
    dirty: bool,
    out: VecDeque<String>,
    /// Output lines scrolled back from the bottom.
    out_back: usize,
    focus: Pane,
    pending: Vec<mpsc::Receiver<String>>,
    last_out: String,
    polled: Option<Instant>,
}

static ST: Mutex<St> = Mutex::new(St {
    files: Vec::new(),
    running: Vec::new(),
    sel: 0,
    list_top: 0,
    lines: Vec::new(),
    cy: 0,
    cx: 0,
    top: 0,
    left: 0,
    file: None,
    dirty: false,
    out: VecDeque::new(),
    out_back: 0,
    focus: Pane::Editor,
    pending: Vec::new(),
    last_out: String::new(),
    polled: None,
});

fn byte_at(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map_or(s.len(), |(b, _)| b)
}

fn clen(s: &str) -> usize {
    s.chars().count()
}

impl St {
    fn fix(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cy = self.cy.min(self.lines.len() - 1);
        self.cx = self.cx.min(clen(&self.lines[self.cy]));
    }

    fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn set_text(&mut self, t: &str) {
        self.lines = t.replace("\r\n", "\n").replace('\t', TAB).split('\n').map(String::from).collect();
        (self.cy, self.cx, self.top, self.left, self.dirty) = (0, 0, 0, 0, false);
        self.fix();
    }

    fn log(&mut self, l: &str) {
        for l in l.lines() {
            self.out.push_back(l.to_string());
        }
        while self.out.len() > KEEP_OUT {
            self.out.pop_front();
        }
        self.out_back = 0;
        self.last_out = l.to_string();
    }

    fn insert(&mut self, s: &str) {
        self.fix();
        let b = byte_at(&self.lines[self.cy], self.cx);
        self.lines[self.cy].insert_str(b, s);
        self.cx += clen(s);
        self.dirty = true;
    }

    fn newline(&mut self) {
        self.fix();
        let b = byte_at(&self.lines[self.cy], self.cx);
        let rest = self.lines[self.cy].split_off(b);
        // keep the indent
        let indent: String = self.lines[self.cy].chars().take_while(|c| *c == ' ').collect();
        self.lines.insert(self.cy + 1, format!("{indent}{rest}"));
        self.cy += 1;
        self.cx = clen(&indent);
        self.dirty = true;
    }

    fn backspace(&mut self) {
        self.fix();
        if self.cx > 0 {
            let l = &mut self.lines[self.cy];
            let b = byte_at(l, self.cx - 1);
            l.remove(b);
            self.cx -= 1;
        } else if self.cy > 0 {
            let l = self.lines.remove(self.cy);
            self.cy -= 1;
            self.cx = clen(&self.lines[self.cy]);
            self.lines[self.cy] += &l;
        } else {
            return;
        }
        self.dirty = true;
    }

    fn delete(&mut self) {
        self.fix();
        if self.cx < clen(&self.lines[self.cy]) {
            let l = &mut self.lines[self.cy];
            let b = byte_at(l, self.cx);
            l.remove(b);
        } else if self.cy + 1 < self.lines.len() {
            let l = self.lines.remove(self.cy + 1);
            self.lines[self.cy] += &l;
        } else {
            return;
        }
        self.dirty = true;
    }

    /// Scrolls the editor so the cursor shows.
    fn follow(&mut self, rows: usize, cols: usize) {
        let (rows, cols) = (rows.max(1), cols.max(4));
        if self.cy < self.top {
            self.top = self.cy;
        } else if self.cy >= self.top + rows {
            self.top = self.cy + 1 - rows;
        }
        if self.cx < self.left {
            self.left = self.cx;
        } else if self.cx >= self.left + cols {
            self.left = self.cx + 1 - cols;
        }
        let lr = ROWS[2].load(Ordering::Relaxed).max(1);
        if self.sel < self.list_top {
            self.list_top = self.sel;
        } else if self.sel >= self.list_top + lr {
            self.list_top = self.sel + 1 - lr;
        }
    }
}

fn scripts_dir() -> Option<PathBuf> {
    crate::lua::scripts_dir()
}

/// scripts\*.lua then scripts\autorun\*.lua.
fn list_files() -> Vec<String> {
    let Some(dir) = scripts_dir() else { return Vec::new() };
    let mut out = Vec::new();
    for (sub, pre) in [(dir.clone(), ""), (dir.join("autorun"), "autorun/")] {
        let mut v: Vec<String> = std::fs::read_dir(&sub)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lua")))
            .filter_map(|p| p.file_stem().map(|s| format!("{pre}{}", s.to_string_lossy())))
            .collect();
        v.sort_by_key(|s| s.to_ascii_lowercase());
        out.extend(v);
    }
    out
}

/// scripts\<name>.lua, or None for a name that would leave the scripts folder.
fn path_of(name: &str) -> Option<PathBuf> {
    crate::lua::script_path(name)
}

/// The menu, the chat or another overlay has the keys.
fn busy() -> bool {
    host().is_none_or(|h| h.ui_state() & (api::UI_MENU_OPEN | api::UI_CHAT_TYPING | api::UI_OTHER_OVERLAY) != 0)
}

fn refresh_files(s: &mut St) {
    s.files = list_files();
    if let Some(f) = &s.file
        && let Some(i) = s.files.iter().position(|x| x == f)
    {
        s.sel = i;
    }
    s.sel = s.sel.min(s.files.len().saturating_sub(1));
}

fn new_name(files: &[String]) -> String {
    (1..).map(|i| format!("scratch{i}")).find(|n| !files.contains(n)).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// worker tick

pub fn tick() {
    let keys: Vec<(u16, bool, bool)> = KEYS.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
    let open = OPEN.load(Ordering::Relaxed);
    let out: Vec<String> = lock(&OUT).drain(..).collect();
    let mut s = lock(&ST);
    let mut changed = false;
    for l in out {
        s.out.push_back(l.clone());
        s.last_out = l;
        changed = true;
    }
    while s.out.len() > KEEP_OUT {
        s.out.pop_front();
    }
    if changed {
        s.out_back = 0;
    }
    // first results of what the console ran (dropped when lua.rs already said the same)
    let mut firsts = Vec::new();
    s.pending.retain(|rx| match rx.try_recv() {
        Ok(m) => {
            firsts.push(m);
            false
        }
        Err(mpsc::TryRecvError::Empty) => true,
        Err(mpsc::TryRecvError::Disconnected) => false,
    });
    for m in firsts {
        if !s.out.iter().rev().take(4).any(|l| *l == m) {
            s.log(&format!("= {m}"));
        }
        changed = true;
    }
    if !open && keys.is_empty() {
        if changed {
            bump();
        }
        return;
    }
    if s.polled.is_none_or(|t| t.elapsed().as_millis() >= 500) {
        s.polled = Some(Instant::now());
        let r = crate::lua::running();
        if r != s.running {
            s.running = r;
            changed = true;
        }
    }
    for (vk, shift, ctrl) in keys {
        changed = true;
        if vk == 0 {
            refresh_files(&mut s);
            s.fix();
            continue;
        }
        if key(&mut s, vk, shift, ctrl) {
            break;
        }
    }
    if changed {
        let (rows, cols) = (ROWS[0].load(Ordering::Relaxed), COLS.load(Ordering::Relaxed));
        s.follow(rows, cols);
        bump();
    }
}

static COLS: AtomicUsize = AtomicUsize::new(80);

/// One key; true = the console closed.
fn key(s: &mut St, vk: u16, shift: bool, ctrl: bool) -> bool {
    match (vk, ctrl) {
        (0x1b, _) => {
            set_open(false);
            return true;
        }
        (0x74, _) | (0x0d, true) => run_editor(s),
        (0x53, true) => save(s),
        (0x4f, true) => load_sel(s),
        (0x52, true) => run_sel(s),
        (0xbe, true) => s.log(&crate::lua::stop_all()),
        (0x4c, true) => {
            s.out.clear();
            s.out_back = 0;
        }
        (0x09, true) => s.focus = cycle(s.focus, !shift),
        (0x09, false) if shift || s.focus != Pane::Editor => s.focus = cycle(s.focus, !shift),
        (0x21 | 0x22, true) => scroll_out(s, vk == 0x21),
        (_, true) => {}
        _ => match s.focus {
            Pane::List => match vk {
                0x26 => s.sel = s.sel.saturating_sub(1),
                0x28 => s.sel = (s.sel + 1).min(s.files.len().saturating_sub(1)),
                0x21 => s.sel = s.sel.saturating_sub(ROWS[2].load(Ordering::Relaxed)),
                0x22 => s.sel = (s.sel + ROWS[2].load(Ordering::Relaxed)).min(s.files.len().saturating_sub(1)),
                0x24 => s.sel = 0,
                0x23 => s.sel = s.files.len().saturating_sub(1),
                0x0d => load_sel(s),
                _ => {}
            },
            Pane::Output => match vk {
                0x26 | 0x21 => scroll_out(s, true),
                0x28 | 0x22 => scroll_out(s, false),
                0x23 => s.out_back = 0,
                _ => {}
            },
            Pane::Editor => edit(s, vk, shift),
        },
    }
    false
}

fn cycle(p: Pane, fwd: bool) -> Pane {
    const ORDER: [Pane; 3] = [Pane::List, Pane::Editor, Pane::Output];
    let i = ORDER.iter().position(|x| *x == p).unwrap_or(1);
    ORDER[(i + if fwd { 1 } else { 2 }) % 3]
}

fn scroll_out(s: &mut St, up: bool) {
    let page = ROWS[1].load(Ordering::Relaxed).max(2) - 1;
    let max = s.out.len().saturating_sub(ROWS[1].load(Ordering::Relaxed));
    s.out_back = if up { (s.out_back + page).min(max) } else { s.out_back.saturating_sub(page) };
}

fn edit(s: &mut St, vk: u16, shift: bool) {
    s.fix();
    let page = ROWS[0].load(Ordering::Relaxed).max(2) - 1;
    match vk {
        0x0d => s.newline(),
        0x08 => s.backspace(),
        0x2e => s.delete(),
        0x09 => s.insert(TAB),
        0x25 if s.cx > 0 => s.cx -= 1,
        0x25 if s.cy > 0 => {
            s.cy -= 1;
            s.cx = clen(&s.lines[s.cy]);
        }
        0x27 if s.cx < clen(&s.lines[s.cy]) => s.cx += 1,
        0x27 if s.cy + 1 < s.lines.len() => (s.cy, s.cx) = (s.cy + 1, 0),
        0x26 => s.cy = s.cy.saturating_sub(1),
        0x28 => s.cy = (s.cy + 1).min(s.lines.len() - 1),
        0x21 => s.cy = s.cy.saturating_sub(page),
        0x22 => s.cy = (s.cy + page).min(s.lines.len() - 1),
        0x24 => s.cx = if s.cx == 0 { s.lines[s.cy].chars().take_while(|c| *c == ' ').count() } else { 0 },
        0x23 => s.cx = clen(&s.lines[s.cy]),
        _ => {
            if let Some(c) = api::char_of(vk, shift) {
                s.insert(&c.to_string());
            }
        }
    }
    s.fix();
}

fn sel_name(s: &St) -> Option<String> {
    s.files.get(s.sel).cloned()
}

fn run_editor(s: &mut St) {
    let code = s.text();
    if code.trim().is_empty() {
        s.log("lua: the editor is empty");
        return;
    }
    let name = s.file.clone().map_or_else(|| "console".to_string(), |f| format!("{f} (editor)"));
    s.log(&format!("> run {name}"));
    match crate::lua::start_code(&name, &code) {
        Ok(rx) => s.pending.push(rx),
        Err(e) => s.log(&e),
    }
}

fn run_sel(s: &mut St) {
    let Some(n) = sel_name(s) else { return s.log("lua: no script selected") };
    s.log(&format!("> run {n}"));
    match crate::lua::start_file(&n) {
        Ok(rx) => s.pending.push(rx),
        Err(e) => s.log(&e),
    }
}

fn load_sel(s: &mut St) {
    let Some(n) = sel_name(s) else { return s.log("lua: no script selected") };
    let Some(p) = path_of(&n) else { return s.log(&format!("lua: bad script name {n}")) };
    match api::read_capped(&p, crate::lua::MAX_SCRIPT_FILE).and_then(|t| t.ok_or_else(|| format!("{}: not there any more", p.display()))) {
        Ok(t) => {
            s.set_text(&t);
            s.file = Some(n.clone());
            s.focus = Pane::Editor;
            s.log(&format!("loaded {n}.lua"));
        }
        Err(e) => s.log(&format!("lua: cannot read {e}")),
    }
}

fn save(s: &mut St) {
    let n = s.file.clone().unwrap_or_else(|| new_name(&s.files));
    let Some(p) = path_of(&n) else { return s.log(&format!("lua: cannot save as {n}: no scripts folder, or a name outside it")) };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::write(&p, s.text().replace('\n', "\r\n")) {
        Ok(()) => {
            s.file = Some(n.clone());
            s.dirty = false;
            refresh_files(s);
            s.log(&format!("saved {}", p.display()));
        }
        Err(e) => s.log(&format!("lua: cannot write {}: {e}", p.display())),
    }
}

// ---------------------------------------------------------------------------------------------
// paint (overlay thread)

// the Altify theme (brand.rs), shared with Altify M.A.P
const BG: u32 = crate::brand::INK;
const PANEL: u32 = crate::brand::PANEL;
const EDGE: u32 = crate::brand::EDGE;
const FOCUS: u32 = crate::brand::TEAL;
const TEXT: u32 = crate::brand::TEXT;
const DIM: u32 = crate::brand::DIM;
const COMMENT: u32 = 0xff6a_9955;
const STRING: u32 = 0xffce_9178;
const KEYWORD: u32 = 0xff56_9cd6;
const ERR: u32 = 0xffff_6b6b;
const RUN: u32 = 0xff5c_e07a;
const SEL: u32 = crate::brand::SELECT;

struct Text {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    s: String,
    c: u32,
    mono: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn rect(px: &mut [u32], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, c: u32) {
    let (x0, x1) = (x.clamp(0, w), (x + rw).clamp(0, w));
    if x0 >= x1 {
        return;
    }
    for yy in y.max(0)..(y + rh).min(h) {
        let row = (yy * w) as usize;
        if let Some(r) = px.get_mut(row + x0 as usize..row + x1 as usize) {
            r.fill(c);
        }
    }
}

fn frame(px: &mut [u32], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, c: u32) {
    rect(px, w, h, x, y, rw, 2, c);
    rect(px, w, h, x, y + rh - 2, rw, 2, c);
    rect(px, w, h, x, y, 2, rh, c);
    rect(px, w, h, x + rw - 2, y, 2, rh, c);
}

fn draw_texts(px: &mut [u32], w: i32, h: i32, texts: &[Text], size: i32) {
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let dc = CreateCompatibleDC(screen);
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if !bmp.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
            let old = SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT as i32);
            let (mono_face, ui_face) = (wide("Consolas"), wide(&host().map_or_else(|| "Segoe UI".to_string(), |h| h.font())));
            let mono = CreateFontW(-size, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, FIXED_PITCH as u32, mono_face.as_ptr());
            let ui = CreateFontW(-size, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, ui_face.as_ptr());
            let of = SelectObject(dc, mono);
            for t in texts {
                SelectObject(dc, if t.mono { mono } else { ui });
                SetTextColor(dc, (t.c & 0xff) << 16 | (t.c & 0xff00) | (t.c >> 16 & 0xff));
                let s = wide(&t.s);
                let mut r = RECT { left: t.x, top: t.y, right: t.x + t.w, bottom: t.y + t.h };
                DrawTextW(dc, s.as_ptr(), (s.len() - 1) as i32, &mut r, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | if t.mono { 0 } else { DT_END_ELLIPSIS });
            }
            SelectObject(dc, of);
            DeleteObject(mono);
            DeleteObject(ui);
            GdiFlush();
            let n = px.len();
            for (o, v) in px.iter_mut().zip(std::slice::from_raw_parts(bits as *const u32, n)) {
                *o = v | 0xff00_0000;
            }
            SelectObject(dc, old);
            DeleteObject(bmp);
        }
        DeleteDC(dc);
        ReleaseDC(std::ptr::null_mut(), screen);
    }
}

const KEYWORDS: [&str; 22] = ["and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while"];

/// A line split into coloured runs: comments, strings, keywords, the rest.
fn colour_runs(l: &str) -> Vec<(String, u32)> {
    let cs: Vec<char> = l.chars().collect();
    let mut out: Vec<(String, u32)> = Vec::new();
    let mut add = |s: String, c: u32| match out.last_mut() {
        Some(last) if last.1 == c => last.0 += &s,
        _ => out.push((s, c)),
    };
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '-' && cs.get(i + 1) == Some(&'-') {
            add(cs[i..].iter().collect(), COMMENT);
            break;
        }
        if c == '"' || c == '\'' {
            let mut j = i + 1;
            while j < cs.len() && cs[j] != c {
                j += if cs[j] == '\\' { 2 } else { 1 };
            }
            let j = (j + 1).min(cs.len());
            add(cs[i..j].iter().collect(), STRING);
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < cs.len() && (cs[j].is_alphanumeric() || cs[j] == '_') {
                j += 1;
            }
            let w: String = cs[i..j].iter().collect();
            let col = if KEYWORDS.contains(&w.as_str()) { KEYWORD } else { TEXT };
            add(w, col);
            i = j;
            continue;
        }
        add(c.to_string(), TEXT);
        i += 1;
    }
    out
}

static FRAME: Mutex<Option<(u64, i32, i32, Arc<Vec<u32>>, i32, i32)>> = Mutex::new(None);

/// The console as BGRA pixels for a game window of client_w x client_h: (w, h, pixels), the
/// same Arc while nothing changed.
pub fn render(client_w: i32, client_h: i32) -> Option<(i32, i32, Arc<Vec<u32>>)> {
    if !is_open() || client_w < 200 || client_h < 200 {
        return None;
    }
    let now = GEN.load(Ordering::Relaxed);
    let mut f = lock(&FRAME);
    if let Some((g, cw, ch, px, w, h)) = f.as_ref()
        && (*g, *cw, *ch) == (now, client_w, client_h)
    {
        return Some((*w, *h, px.clone()));
    }
    let (w, h) = ((client_w as f32 * 0.86) as i32, (client_h as f32 * 0.86) as i32);
    let px = Arc::new(paint(w, h));
    *f = Some((now, client_w, client_h, px.clone(), w, h));
    Some((w, h, px))
}

fn paint(w: i32, h: i32) -> Vec<u32> {
    let mut s = lock(&ST);
    s.fix();
    let k = (h as f32 / 900.0).clamp(0.6, 2.5);
    let size = (16.0 * k) as i32;
    let lh = (size as f32 * 1.3) as i32;
    let cw = (size as f32 * 0.55).max(1.0);
    let pad = (8.0 * k) as i32;
    let mut px = vec![BG; (w * h) as usize];
    let mut texts: Vec<Text> = Vec::new();
    let mut text = |x: i32, y: i32, tw: i32, s: String, c: u32, mono: bool| texts.push(Text { x, y, w: tw, h: lh, s, c, mono });
    // title bar: the Altify banner, mark and title; a footer with the keys and the credit
    let head = lh * 2 + pad * 2;
    let foot = lh + pad;
    {
        let mut b = crate::brand::Buf { px: &mut px, w, h };
        b.banner(0, 0, w, head, 1.0);
        b.mark(head as f32 * 0.5, head as f32 * 0.47, head as f32 * 0.32);
        b.rect(0, h - foot, w, foot, PANEL);
        b.rect(0, h - foot, w, 2, EDGE);
        b.mark((w - pad - lh * 5) as f32, (h - foot / 2) as f32, lh as f32 * 0.42);
    }
    let file = s.file.as_deref().map_or_else(|| "(new)".to_string(), |f| format!("{f}.lua{}", if s.dirty { " *" } else { "" }));
    let tx = (head as f32 * 0.95) as i32;
    text(tx, pad, w / 2, crate::brand::LUA_TITLE.into(), TEXT, false);
    text(tx, pad + lh, w / 2, file, FOCUS, false);
    let hint = "Ctrl+Enter/F5 run  Ctrl+R run file  Ctrl+S save  Ctrl+O load  Ctrl+. stop all  Ctrl+L clear  Ctrl+Tab pane  Esc close";
    text(pad, h - foot, w - pad * 2 - lh * 6, hint.to_string(), DIM, false);
    text(w - pad - lh * 4 - pad / 2, h - foot, lh * 4 + pad, crate::brand::FOOTER.into(), FOCUS, false);
    let h = h - foot;
    // panes
    let list_w = w / 5;
    let out_h = (h - head) * 3 / 10;
    let (lx, ly, lhh) = (0, head, h - head);
    let (ex, ey, ew, eh) = (list_w, head, w - list_w, h - head - out_h);
    let (ox, oy, ow, oh) = (list_w, head + eh, w - list_w, out_h);
    rect(&mut px, w, h, lx, ly, list_w, lhh, PANEL);
    for (x, y, pw, ph, p) in [(lx, ly, list_w, lhh, Pane::List), (ex, ey, ew, eh, Pane::Editor), (ox, oy, ow, oh, Pane::Output)] {
        frame(&mut px, w, h, x, y, pw, ph, if s.focus == p { FOCUS } else { EDGE });
    }
    // list
    let list_rows = ((lhh - pad * 2) / lh - 1).max(1) as usize;
    ROWS[2].store(list_rows, Ordering::Relaxed);
    text(lx + pad, ly + pad, list_w - pad * 2, "scripts".into(), DIM, false);
    if s.files.is_empty() {
        text(lx + pad, ly + pad + lh, list_w - pad * 2, "(no .lua in scripts)".into(), DIM, false);
    }
    let top = s.list_top.min(s.files.len().saturating_sub(1));
    for (r, i) in (top..s.files.len()).take(list_rows).enumerate() {
        let y = ly + pad + lh * (r as i32 + 1);
        let n = &s.files[i];
        let on = s.running.iter().any(|x| x == n);
        if i == s.sel {
            rect(&mut px, w, h, lx + 2, y, list_w - 4, lh, SEL);
        }
        let dot = if on { "\u{25cf}" } else { "\u{25cb}" };
        text(lx + pad, y, lh, dot.into(), if on { RUN } else { DIM }, false);
        text(lx + pad + lh, y, list_w - pad * 2 - lh, format!("{n}{}", if on { "  running" } else { "" }), if on { RUN } else { TEXT }, false);
    }
    // editor
    let rows = ((eh - pad * 2) / lh).max(1) as usize;
    let gutter = (cw * 5.0) as i32;
    let cols = (((ew - pad * 2 - gutter) as f32) / cw).max(4.0) as usize;
    ROWS[0].store(rows, Ordering::Relaxed);
    COLS.store(cols, Ordering::Relaxed);
    let (rows_now, cols_now) = (rows, cols);
    s.follow(rows_now, cols_now);
    let x0 = ex + pad + gutter;
    for (r, i) in (s.top..s.lines.len()).take(rows).enumerate() {
        let y = ey + pad + lh * r as i32;
        text(ex + pad, y, gutter, format!("{:>4}", i + 1), DIM, true);
        let vis: String = s.lines[i].chars().skip(s.left).take(cols + 1).collect();
        let mut col = 0usize;
        for (run, c) in colour_runs(&vis) {
            let n = clen(&run);
            text(x0 + (col as f32 * cw) as i32, y, ((n + 1) as f32 * cw) as i32 + 2, run, c, true);
            col += n;
        }
    }
    if s.focus == Pane::Editor && s.cy >= s.top && s.cx >= s.left {
        let (cx, cy) = (x0 + ((s.cx - s.left) as f32 * cw) as i32, ey + pad + lh * (s.cy - s.top) as i32);
        rect(&mut px, w, h, cx, cy + 2, (2.0 * k).max(2.0) as i32, lh - 4, FOCUS);
    }
    // output
    let orows = ((oh - pad * 2) / lh - 1).max(1) as usize;
    ROWS[1].store(orows, Ordering::Relaxed);
    let back = s.out_back.min(s.out.len().saturating_sub(orows));
    text(ox + pad, oy + pad, ow - pad * 2, if back > 0 { format!("output (scrolled back {back})") } else { "output".into() }, DIM, false);
    let end = s.out.len() - back;
    let start = end.saturating_sub(orows);
    for (r, l) in s.out.range(start..end).enumerate() {
        let lower = l.to_ascii_lowercase();
        let c = if lower.contains("error") || lower.contains("cannot") { ERR } else if l.starts_with('>') { DIM } else if l.starts_with("= ") { RUN } else { TEXT };
        let vis: String = l.chars().take(((ow - pad * 2) as f32 / cw) as usize).collect();
        text(ox + pad, oy + pad + lh * (r as i32 + 1), ow - pad * 2, vis, c, true);
    }
    drop(s);
    // h is the panes' height here: the picture is the footer taller
    draw_texts(&mut px, w, h + foot, &texts, size);
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st() -> St {
        let mut s = St {
            files: vec!["a".into(), "autorun/b".into()],
            running: Vec::new(),
            sel: 0,
            list_top: 0,
            lines: Vec::new(),
            cy: 0,
            cx: 0,
            top: 0,
            left: 0,
            file: None,
            dirty: false,
            out: VecDeque::new(),
            out_back: 0,
            focus: Pane::Editor,
            pending: Vec::new(),
            last_out: String::new(),
            polled: None,
        };
        s.fix();
        s
    }

    #[test]
    fn editing() {
        let mut s = st();
        for (vk, sh) in [(0x4c, false), (0x4f, false), (0x47, false), (0x39, true), (0x30, true)] {
            edit(&mut s, vk, sh);
        }
        assert_eq!(s.text(), "log()");
        edit(&mut s, 0x25, false);
        edit(&mut s, 0xde, false);
        edit(&mut s, 0x0d, false);
        assert_eq!(s.text(), "log('\n)");
        assert_eq!((s.cy, s.cx), (1, 0));
        edit(&mut s, 0x08, false);
        assert_eq!(s.text(), "log(')");
        edit(&mut s, 0x24, false);
        edit(&mut s, 0x09, false);
        assert_eq!(s.text(), "    log(')");
        edit(&mut s, 0x0d, false);
        assert_eq!(s.lines, vec!["    ".to_string(), "    log(')".to_string()]);
        edit(&mut s, 0x23, false);
        edit(&mut s, 0x2e, false);
        assert_eq!(s.cx, 10);
        s.set_text("a\r\n\tb");
        assert_eq!(s.lines, vec!["a".to_string(), "    b".to_string()]);
    }

    #[test]
    fn panes_and_keys() {
        let mut s = st();
        assert!(!key(&mut s, 0x09, false, true));
        assert_eq!(s.focus, Pane::Output);
        key(&mut s, 0x09, false, false);
        assert_eq!(s.focus, Pane::List);
        key(&mut s, 0x28, false, false);
        assert_eq!(s.sel, 1);
        key(&mut s, 0x28, false, false);
        assert_eq!(s.sel, 1);
        s.log("x");
        key(&mut s, 0x4c, false, true);
        assert!(s.out.is_empty());
        assert_eq!(new_name(&["scratch1".into()]), "scratch2");
    }

    #[test]
    fn keys_and_settings() {
        let taken = |k: u16| [0x77, 0x75, 0x71].contains(&k);
        assert_eq!(next_f_key(0x73, &taken), 0x74);
        assert_eq!(next_f_key(0x74, &taken), 0x76);
        assert_eq!(parse_key("# x\nkey=0x74\n"), Some(0x74));
        assert_eq!(parse_key("key=0x10"), None);
        assert_eq!(parse_key("key=0x0"), Some(0));
    }

    #[test]
    fn rects_off_the_edge_do_not_panic() {
        let mut px = vec![0u32; 16];
        rect(&mut px, 4, 4, 10, 3, 5, 5, 1);
        rect(&mut px, 4, 4, -10, -10, 5, 5, 1);
        rect(&mut px, 4, 4, 3, 3, -2, 9, 1);
        assert!(px.iter().all(|&p| p == 0));
        rect(&mut px, 4, 4, 3, 3, 9, 9, 1);
        assert_eq!(px[15], 1);
        assert_eq!(px.iter().filter(|&&p| p == 1).count(), 1);
    }

    #[test]
    fn colours() {
        let r = colour_runs("local x = \"a--b\" -- hi");
        assert_eq!(r[0], ("local".to_string(), KEYWORD));
        assert!(r.iter().any(|x| x == &("\"a--b\"".to_string(), STRING)));
        assert_eq!(r.last().unwrap(), &("-- hi".to_string(), COMMENT));
        assert_eq!(r.iter().map(|x| x.0.as_str()).collect::<String>(), "local x = \"a--b\" -- hi");
    }
}
