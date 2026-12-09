// Plugin side of the worldsmith-expanded plugin ABI (GPL-3.0-or-later). The `abi` module is
// copied verbatim from worldsmith core/src/plugin.rs: keep it in step with the host.
#![allow(dead_code)]

pub mod abi {
    use std::ffi::{c_char, c_void};

    /// Major changes break plugins; minor ones only add fields at the end of `Api`.
    pub const ABI_MAJOR: u32 = 1;
    pub const ABI_MINOR: u32 = 0;
    pub const ABI_VERSION: u32 = ABI_MAJOR << 16 | ABI_MINOR;
    pub const INIT_SYMBOL: &str = "worldsmith_plugin_init";

    /// UTF-8 text, not NUL terminated. Valid only for the duration of the call it is passed to.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Str {
        pub ptr: *const u8,
        pub len: usize,
    }

    impl Str {
        pub fn new(s: &str) -> Self {
            Str { ptr: s.as_ptr(), len: s.len() }
        }
        /// # Safety
        /// `ptr` must point at `len` readable bytes (or be null).
        pub unsafe fn to_string_lossy(&self) -> String {
            if self.ptr.is_null() || self.len == 0 {
                return String::new();
            }
            String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(self.ptr, self.len) }).into_owned()
        }
    }

    /// Receives text the host gives back (setting values, paths, replies).
    pub type Sink = unsafe extern "C" fn(ctx: *mut c_void, text: Str);
    /// Per frame on the game script thread: natives may be called synchronously in here.
    pub type TickFn = unsafe extern "C" fn(user: *mut c_void);
    /// Overlay window thread. Draw into `frame` (GDI on `hdc` or straight into `bits`,
    /// premultiplied BGRA, top-down). Return 1 if a picture was drawn, 0 to show nothing.
    pub type DrawFn = unsafe extern "C" fn(user: *mut c_void, frame: *mut Frame) -> i32;
    /// Low-level keyboard hook thread: be quick. Return 1 to capture the key (the game and the
    /// menu do not see it), 0 to pass it on.
    pub type KeyFn = unsafe extern "C" fn(user: *mut c_void, vk: u32, down: i32, alt: i32) -> i32;
    /// A chat or devcmd verb on the worker thread. `line` is the whole line (verb first, no
    /// slash). Write the reply to `sink`. Return 1 if handled, 0 to let the host try others.
    pub type VerbFn = unsafe extern "C" fn(user: *mut c_void, line: Str, sink: Sink, sink_ctx: *mut c_void) -> i32;
    /// An async native finished (script thread). `ret` is 4 return slots, null when it failed.
    pub type NativeDone = unsafe extern "C" fn(user: *mut c_void, ok: i32, ret: *const u64);
    /// An async teleport or command line finished (worker thread).
    pub type ReplyFn = unsafe extern "C" fn(user: *mut c_void, text: Str);
    pub type ShutdownFn = unsafe extern "C" fn();

    pub const VERB_CHAT: u32 = 1;
    pub const VERB_DEVCMD: u32 = 2;
    pub const LINE_CHAT: u32 = 0;
    pub const LINE_DEVCMD: u32 = 1;

    /// `ui_state` bits.
    pub const UI_MENU_OPEN: u32 = 1;
    pub const UI_CHAT_TYPING: u32 = 2;
    pub const UI_CHAT_VISIBLE: u32 = 4;
    /// Another plugin's (or a host) full-screen overlay is showing.
    pub const UI_OTHER_OVERLAY: u32 = 8;
    pub const UI_GAME_FOCUSED: u32 = 16;

    pub const OK: i32 = 1;
    pub const ERR_NO_NATIVE: i32 = 0;
    pub const ERR_WRONG_THREAD: i32 = -1;
    pub const ERR_BAD_ARGS: i32 = -2;
    pub const ERR_NOT_READY: i32 = -3;

    #[repr(C)]
    pub struct Frame {
        /// A memory DC with a 32-bit top-down DIB of `width` x `height` selected.
        pub hdc: *mut c_void,
        pub bits: *mut u32,
        pub width: i32,
        pub height: i32,
        /// The game window's client size (the frame covers all of it).
        pub client_w: i32,
        pub client_h: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Player {
        /// The player ped's game pointer (0 if none).
        pub ped: u64,
        /// The vehicle the player is in, 0 on foot.
        pub vehicle: u64,
        pub pos: [f32; 3],
    }

    #[repr(C)]
    pub struct PluginInfo {
        /// The ABI_VERSION the plugin was built against.
        pub abi_version: u32,
        /// size_of::<PluginInfo>() of the plugin's build.
        pub size: u32,
        /// NUL-terminated UTF-8, static for the plugin's life.
        pub name: *const c_char,
        pub version: *const c_char,
        pub description: *const c_char,
        /// Called once at unload, after the host stopped calling the plugin's callbacks. Join any
        /// thread the plugin started: its code is unmapped right after.
        pub shutdown: Option<ShutdownFn>,
        /// Called once at unload before `shutdown`, while every callback (the script-thread tick
        /// too) still runs: give the game back what the plugin holds (cameras, frozen entities).
        pub unloading: Option<ShutdownFn>,
    }

    /// The host's table. Every function takes the plugin's own `handle` first.
    #[repr(C)]
    pub struct Api {
        pub abi_version: u32,
        pub size: u32,
        pub handle: *mut c_void,
        /// NUL-terminated worldsmith core version.
        pub host_version: *const c_char,

        pub log: unsafe extern "C" fn(h: *mut c_void, text: Str),
        /// Script thread only (inside a TickFn or NativeDone). `out` gets 4 slots.
        pub native: unsafe extern "C" fn(h: *mut c_void, id: u64, args: *const u64, argc: u32, out: *mut u64) -> i32,
        /// Any thread: runs on the next script frame, then calls `done` there.
        pub native_async: unsafe extern "C" fn(h: *mut c_void, id: u64, args: *const u64, argc: u32, done: Option<NativeDone>, user: *mut c_void) -> i32,
        pub on_script_thread: unsafe extern "C" fn() -> i32,
        pub on_tick: unsafe extern "C" fn(h: *mut c_void, f: TickFn, user: *mut c_void) -> i32,
        pub on_overlay: unsafe extern "C" fn(h: *mut c_void, f: DrawFn, user: *mut c_void) -> i32,
        /// Show (1) or hide (0) this plugin's overlay. While shown it takes the screen like the map.
        pub overlay_visible: unsafe extern "C" fn(h: *mut c_void, on: i32),
        /// The picture changed: the DrawFn is called again on the next overlay tick.
        pub request_redraw: unsafe extern "C" fn(h: *mut c_void),
        pub on_key: unsafe extern "C" fn(h: *mut c_void, f: KeyFn, user: *mut c_void) -> i32,
        /// `flags`: VERB_CHAT | VERB_DEVCMD.
        pub add_verb: unsafe extern "C" fn(h: *mut c_void, verb: Str, flags: u32, help: Str, f: VerbFn, user: *mut c_void) -> i32,
        /// 1 and the value to `sink` if the key is set.
        pub setting_get: unsafe extern "C" fn(h: *mut c_void, key: Str, sink: Sink, ctx: *mut c_void) -> i32,
        pub setting_set: unsafe extern "C" fn(h: *mut c_void, key: Str, value: Str) -> i32,
        /// The mod's data folder (mods\worldsmith), no trailing slash.
        pub data_dir: unsafe extern "C" fn(h: *mut c_void, sink: Sink, ctx: *mut c_void),
        /// Memory reads, any thread.
        pub player: unsafe extern "C" fn(h: *mut c_void, out: *mut Player) -> i32,
        /// Not on the script thread: blocks until done, reply to `sink`.
        pub teleport: unsafe extern "C" fn(h: *mut c_void, x: f32, y: f32, z: f32, in_vehicle: i32, sink: Option<Sink>, ctx: *mut c_void) -> i32,
        /// Any thread: queued to the worker, `done` called there.
        pub teleport_async: unsafe extern "C" fn(h: *mut c_void, x: f32, y: f32, z: f32, in_vehicle: i32, done: Option<ReplyFn>, user: *mut c_void) -> i32,
        /// Not on the script thread: runs a chat (LINE_CHAT) or devcmd (LINE_DEVCMD) line.
        pub run_line: unsafe extern "C" fn(h: *mut c_void, kind: u32, line: Str, sink: Option<Sink>, ctx: *mut c_void) -> i32,
        pub run_line_async: unsafe extern "C" fn(h: *mut c_void, kind: u32, line: Str, done: Option<ReplyFn>, user: *mut c_void) -> i32,
        /// The menu language's text for an English menu string (the string itself if none).
        pub translate: unsafe extern "C" fn(h: *mut c_void, text: Str, sink: Sink, ctx: *mut c_void),
        /// A line in the chat box.
        pub say: unsafe extern "C" fn(h: *mut c_void, text: Str),
        pub ui_state: unsafe extern "C" fn(h: *mut c_void) -> u32,
        /// Claim a virtual key as this plugin's open key (0 releases). 0 if another owner has it.
        pub claim_key: unsafe extern "C" fn(h: *mut c_void, vk: u32) -> i32,
        /// 1 if the menu or another plugin owns `vk`.
        pub key_taken: unsafe extern "C" fn(h: *mut c_void, vk: u32) -> i32,
        /// The menu's UI font face for the current language.
        pub font: unsafe extern "C" fn(h: *mut c_void, sink: Sink, ctx: *mut c_void),
        /// Not on the script thread: the ground height under x, y probing down from `from_z`.
        pub ground_z: unsafe extern "C" fn(h: *mut c_void, x: f32, y: f32, from_z: f32, out: *mut f32) -> i32,
    }

    /// Accepts a plugin built against `v`: same major, minor not newer than this host's.
    pub fn compatible(v: u32) -> bool {
        v >> 16 == ABI_MAJOR && (v & 0xffff) <= ABI_MINOR
    }
}

pub use abi::*;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

/// The host's table, kept for the plugin's life (set once in init).
pub struct Host {
    api: *const Api,
}

// the table is the host's, read-only and valid until our shutdown returns
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

static HOST: OnceLock<Host> = OnceLock::new();

/// The host, once `install` accepted it.
pub fn host() -> Option<&'static Host> {
    HOST.get()
}

/// Version check of the host's table: same major, minor at least ours, table at least our size.
pub fn host_ok(api: *const Api) -> bool {
    let Some(a) = (unsafe { api.as_ref() }) else { return false };
    a.abi_version >> 16 == ABI_MAJOR && (a.abi_version & 0xffff) >= ABI_MINOR && a.size as usize >= std::mem::size_of::<Api>()
}

/// Keeps the table if it fits this plugin. False: return null from init.
pub fn install(api: *const Api) -> bool {
    if !host_ok(api) {
        return false;
    }
    HOST.set(Host { api }).is_ok() || HOST.get().is_some_and(|h| h.api == api)
}

unsafe extern "C" fn into_string(ctx: *mut c_void, t: Str) {
    unsafe { (*(ctx as *mut String)).push_str(&t.to_string_lossy()) };
}

fn collect(f: impl FnOnce(Sink, *mut c_void)) -> String {
    let mut s = String::new();
    f(into_string, &mut s as *mut String as *mut c_void);
    s
}

/// A static NUL-terminated string for PluginInfo.
#[macro_export]
macro_rules! cstr {
    ($s:expr) => {
        concat!($s, "\0").as_ptr() as *const std::ffi::c_char
    };
}

impl Host {
    fn a(&self) -> &Api {
        unsafe { &*self.api }
    }
    fn h(&self) -> *mut c_void {
        self.a().handle
    }
    pub fn host_version(&self) -> String {
        unsafe { std::ffi::CStr::from_ptr(self.a().host_version) }.to_string_lossy().into_owned()
    }
    pub fn log(&self, text: &str) {
        unsafe { (self.a().log)(self.h(), Str::new(text)) }
    }
    /// Script thread only (inside a tick or a NativeDone).
    pub fn native(&self, id: u64, args: &[u64]) -> Result<[u64; 4], i32> {
        let mut out = [0u64; 4];
        match unsafe { (self.a().native)(self.h(), id, args.as_ptr(), args.len() as u32, out.as_mut_ptr()) } {
            OK => Ok(out),
            e => Err(e),
        }
    }
    pub fn native_async(&self, id: u64, args: &[u64], done: Option<NativeDone>, user: *mut c_void) -> i32 {
        unsafe { (self.a().native_async)(self.h(), id, args.as_ptr(), args.len() as u32, done, user) }
    }
    pub fn on_script_thread(&self) -> bool {
        unsafe { (self.a().on_script_thread)() == 1 }
    }
    pub fn on_tick(&self, f: TickFn, user: *mut c_void) -> bool {
        unsafe { (self.a().on_tick)(self.h(), f, user) == OK }
    }
    pub fn on_overlay(&self, f: DrawFn, user: *mut c_void) -> bool {
        unsafe { (self.a().on_overlay)(self.h(), f, user) == OK }
    }
    pub fn overlay_visible(&self, on: bool) {
        unsafe { (self.a().overlay_visible)(self.h(), i32::from(on)) }
    }
    pub fn request_redraw(&self) {
        unsafe { (self.a().request_redraw)(self.h()) }
    }
    pub fn on_key(&self, f: KeyFn, user: *mut c_void) -> bool {
        unsafe { (self.a().on_key)(self.h(), f, user) == OK }
    }
    pub fn add_verb(&self, verb: &str, flags: u32, help: &str, f: VerbFn, user: *mut c_void) -> bool {
        unsafe { (self.a().add_verb)(self.h(), Str::new(verb), flags, Str::new(help), f, user) == OK }
    }
    pub fn setting(&self, key: &str) -> Option<String> {
        let mut found = false;
        let v = collect(|s, c| found = unsafe { (self.a().setting_get)(self.h(), Str::new(key), s, c) } == OK);
        found.then_some(v)
    }
    pub fn set_setting(&self, key: &str, value: &str) -> bool {
        unsafe { (self.a().setting_set)(self.h(), Str::new(key), Str::new(value)) == OK }
    }
    pub fn data_dir(&self) -> PathBuf {
        PathBuf::from(collect(|s, c| unsafe { (self.a().data_dir)(self.h(), s, c) }))
    }
    pub fn player(&self) -> Option<Player> {
        let mut p = Player::default();
        (unsafe { (self.a().player)(self.h(), &mut p) } == OK).then_some(p)
    }
    /// Not on the script thread: blocks until done.
    pub fn teleport(&self, p: [f32; 3], in_vehicle: bool) -> String {
        collect(|s, c| {
            unsafe { (self.a().teleport)(self.h(), p[0], p[1], p[2], i32::from(in_vehicle), Some(s), c) };
        })
    }
    pub fn teleport_async(&self, p: [f32; 3], in_vehicle: bool, done: Option<ReplyFn>, user: *mut c_void) -> i32 {
        unsafe { (self.a().teleport_async)(self.h(), p[0], p[1], p[2], i32::from(in_vehicle), done, user) }
    }
    /// Not on the script thread: a chat (LINE_CHAT) or devcmd (LINE_DEVCMD) line and its reply.
    pub fn run_line(&self, kind: u32, line: &str) -> String {
        collect(|s, c| {
            unsafe { (self.a().run_line)(self.h(), kind, Str::new(line), Some(s), c) };
        })
    }
    pub fn run_line_async(&self, kind: u32, line: &str, done: Option<ReplyFn>, user: *mut c_void) -> i32 {
        unsafe { (self.a().run_line_async)(self.h(), kind, Str::new(line), done, user) }
    }
    pub fn tr(&self, text: &str) -> String {
        collect(|s, c| unsafe { (self.a().translate)(self.h(), Str::new(text), s, c) })
    }
    pub fn say(&self, text: &str) {
        unsafe { (self.a().say)(self.h(), Str::new(text)) }
    }
    pub fn ui_state(&self) -> u32 {
        unsafe { (self.a().ui_state)(self.h()) }
    }
    pub fn claim_key(&self, vk: u32) -> bool {
        unsafe { (self.a().claim_key)(self.h(), vk) == OK }
    }
    pub fn key_taken(&self, vk: u32) -> bool {
        unsafe { (self.a().key_taken)(self.h(), vk) == 1 }
    }
    pub fn font(&self) -> String {
        collect(|s, c| unsafe { (self.a().font)(self.h(), s, c) })
    }
    pub fn ground_z(&self, x: f32, y: f32, from_z: f32) -> Option<f32> {
        let mut z = 0.0;
        (unsafe { (self.a().ground_z)(self.h(), x, y, from_z, &mut z) } == OK).then_some(z)
    }
}

/// The game's name hash (lower-cased Jenkins one-at-a-time).
pub const fn joaat(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        h = h.wrapping_add(b[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// A vector argument in two native slots.
pub fn v3(p: [f32; 3]) -> [u64; 2] {
    [u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32), u64::from(p[2].to_bits())]
}

pub fn to_v3(r: &[u64]) -> [f32; 3] {
    [f32::from_bits(r[0] as u32), f32::from_bits((r[0] >> 32) as u32), f32::from_bits(r[1] as u32)]
}

/// The character a key types on a US layout.
pub fn char_of(vk: u16, shift: bool) -> Option<char> {
    const DIGITS: &[u8; 10] = b")!@#$%^&*(";
    Some(match vk {
        0x20 => ' ',
        0x30..=0x39 if shift => DIGITS[usize::from(vk - 0x30)] as char,
        0x30..=0x39 => (vk as u8) as char,
        0x41..=0x5a if shift => (vk as u8) as char,
        0x41..=0x5a => (vk as u8).to_ascii_lowercase() as char,
        0x60..=0x69 => (b'0' + (vk - 0x60) as u8) as char,
        0x6a => '*',
        0x6b => '+',
        0x6d => '-',
        0x6e => '.',
        0x6f => '/',
        _ => {
            const OEM: [(u16, char, char); 11] = [(0xba, ';', ':'), (0xbb, '=', '+'), (0xbc, ',', '<'), (0xbd, '-', '_'), (0xbe, '.', '>'), (0xbf, '/', '?'), (0xc0, '`', '~'), (0xdb, '[', '{'), (0xdc, '\\', '|'), (0xdd, ']', '}'), (0xde, '\'', '"')];
            let o = OEM.iter().find(|o| o.0 == vk)?;
            if shift { o.2 } else { o.1 }
        }
    })
}

/// Writes a reply into a verb's sink.
pub fn reply(sink: Sink, ctx: *mut c_void, text: &str) {
    unsafe { sink(ctx, Str::new(text)) }
}
