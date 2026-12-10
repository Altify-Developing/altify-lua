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

    /// The 1.1 part of the host's table, after every 1.0 field. Read only when the host's
    /// `size` covers it (a 1.0 host's table ends before it); the plugin still declares 1.0.
    #[repr(C)]
    pub struct Api11 {
        pub base: Api,
        pub spawn_ped: unsafe extern "C" fn(h: *mut c_void, model: Str, x: f32, y: f32, z: f32, heading: f32, out: *mut u64) -> i32,
        pub spawn_vehicle: unsafe extern "C" fn(h: *mut c_void, model: u64, x: f32, y: f32, z: f32, heading: f32, out: *mut u64) -> i32,
        pub delete_entity: unsafe extern "C" fn(h: *mut c_void, e0: u64, e1: u64) -> i32,
        pub place_entity: unsafe extern "C" fn(h: *mut c_void, e0: u64, e1: u64, pos: *const f32, heading: f32, vel: *const f32) -> i32,
        pub ped_action: unsafe extern "C" fn(h: *mut c_void, e0: u64, e1: u64, name: Str, sink: Option<Sink>, ctx: *mut c_void) -> i32,
        pub nearby: unsafe extern "C" fn(h: *mut c_void, kind: u32, x: f32, y: f32, z: f32, r: f32, out: *mut Nearby, max: u32) -> i32,
    }

    pub const NEARBY_PEDS: u32 = 0;
    pub const NEARBY_VEHICLES: u32 = 1;

    /// One entity from `nearby`.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug, PartialEq)]
    pub struct Nearby {
        /// Its script handle (2 slots), for natives.
        pub handle: [u64; 2],
        /// The 64-bit model key.
        pub model: u64,
        pub pos: [f32; 3],
        pub dist: f32,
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
    refusal(a.abi_version, a.size).is_none()
}

/// Why a host table does not fit this plugin, None when it does. Pure: tested without a host.
pub fn refusal(abi_version: u32, size: u32) -> Option<String> {
    let (major, minor) = (abi_version >> 16, abi_version & 0xffff);
    if major != ABI_MAJOR {
        return Some(format!("this worldsmith has plugin ABI {major}.{minor}, the plugin needs {ABI_MAJOR}.x (at least {ABI_MAJOR}.{ABI_MINOR})"));
    }
    if minor < ABI_MINOR {
        return Some(format!("this worldsmith has plugin ABI {major}.{minor}, the plugin needs {ABI_MAJOR}.{ABI_MINOR} or newer"));
    }
    if (size as usize) < std::mem::size_of::<Api>() {
        return Some(format!("the host's API table is {size} bytes, the plugin needs {}", std::mem::size_of::<Api>()));
    }
    None
}

/// Keeps the table if it fits this plugin. False: return null from init. A host of the same
/// major version gets the reason in its log first (its `log` sits at the same place in every 1.x
/// table); a host of another major is not called at all, its table may be laid out differently.
pub fn install(api: *const Api, plugin: &str) -> bool {
    let Some(a) = (unsafe { api.as_ref() }) else { return false };
    if let Some(why) = refusal(a.abi_version, a.size) {
        if a.abi_version >> 16 == ABI_MAJOR && a.size as usize >= std::mem::offset_of!(Api, log) + std::mem::size_of::<usize>() {
            let text = format!("{plugin} not loaded: {why}");
            unsafe { (a.log)(a.handle, Str::new(&text)) };
        }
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
        let p = self.a().host_version;
        if p.is_null() {
            return "?".into();
        }
        unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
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
    /// The 1.1 table, when the host has one.
    fn a11(&self) -> Option<&Api11> {
        (self.a().size as usize >= std::mem::size_of::<Api11>()).then(|| unsafe { &*(self.api as *const Api11) })
    }
    /// Script thread: up to `max` peds or vehicles within `r` m of `at`, nearest first. Err: the
    /// host's error code, or `ERR_NO_NATIVE` when the host is older than 1.1.
    pub fn nearby(&self, kind: u32, at: [f32; 3], r: f32, max: usize) -> Result<Vec<Nearby>, i32> {
        let Some(a) = self.a11() else { return Err(ERR_NO_NATIVE) };
        let mut out = vec![Nearby::default(); max.clamp(1, 1024)];
        let n = unsafe { (a.nearby)(self.h(), kind, at[0], at[1], at[2], r, out.as_mut_ptr(), out.len() as u32) };
        if n < 0 {
            return Err(n);
        }
        out.truncate(n as usize);
        Ok(out)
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

/// Keys the game saw go down while this plugin's overlay was closed. Their key up must reach the
/// game even when the overlay opened in between (it takes every key while open), or the game
/// keeps the key held: W pressed to walk, the overlay opened, W let go, and the player walks on.
pub struct KeyLedger([std::sync::atomic::AtomicU64; 4]);

impl KeyLedger {
    pub const fn new() -> Self {
        use std::sync::atomic::AtomicU64;
        KeyLedger([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)])
    }

    /// Runs the plugin's own key handler and answers for the hook: true swallows the key. A key
    /// up whose key down went to the game goes to the game; the handler still sees it.
    pub fn filter(&self, vk: u32, down: bool, handler: impl FnOnce() -> bool) -> bool {
        use std::sync::atomic::Ordering;
        let (i, bit) = ((vk as usize & 0xff) / 64, 1u64 << (vk & 63));
        if !down {
            let was = self.0[i].fetch_and(!bit, Ordering::SeqCst) & bit != 0;
            let took = handler();
            return took && !was;
        }
        let took = handler();
        if !took {
            self.0[i].fetch_or(bit, Ordering::SeqCst);
        }
        took
    }

    /// Forget every key (the game lost focus: its own key state starts over).
    pub fn clear(&self) {
        for w in &self.0 {
            w.store(0, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl Default for KeyLedger {
    fn default() -> Self {
        Self::new()
    }
}

/// Watches the game's focus from a worker: true once each time the game loses it (key ups are
/// not seen while another window has the keyboard, so held keys must be let go then).
pub struct FocusWatch(std::sync::atomic::AtomicBool);

impl FocusWatch {
    pub const fn new() -> Self {
        FocusWatch(std::sync::atomic::AtomicBool::new(false))
    }
    pub fn lost(&self, ui_state: u32) -> bool {
        let now = ui_state & UI_GAME_FOCUSED != 0;
        self.0.swap(now, std::sync::atomic::Ordering::SeqCst) && !now
    }
}

impl Default for FocusWatch {
    fn default() -> Self {
        Self::new()
    }
}

/// Reads a text file of at most `max` bytes: Ok(None) when it is missing, Err when it is larger
/// or unreadable (the caller logs why and goes on without it).
pub fn read_capped(path: &std::path::Path, max: u64) -> Result<Option<String>, String> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    if meta.len() > max {
        return Err(format!("{}: {} bytes, more than the {} this reads", path.display(), meta.len(), max));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > max {
        return Err(format!("{}: grew past {} bytes while read", path.display(), max));
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Tests: a folder for small files, in the build's target folder when cargo says where that is.
#[cfg(test)]
pub fn scratch_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("test-scratch")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_char;
    use std::mem::{offset_of, size_of};

    /// The 1.0 table on 64-bit Windows, byte for byte: what every 1.x host starts its table with.
    #[test]
    fn table_layout_is_the_1_0_layout() {
        assert_eq!(size_of::<Str>(), 16);
        assert_eq!((offset_of!(Frame, hdc), offset_of!(Frame, bits), offset_of!(Frame, width), offset_of!(Frame, client_h), size_of::<Frame>()), (0, 8, 16, 28, 32));
        assert_eq!((offset_of!(Player, ped), offset_of!(Player, vehicle), offset_of!(Player, pos), size_of::<Player>()), (0, 8, 16, 32));
        assert_eq!((offset_of!(PluginInfo, abi_version), offset_of!(PluginInfo, size), offset_of!(PluginInfo, name), offset_of!(PluginInfo, shutdown), offset_of!(PluginInfo, unloading), size_of::<PluginInfo>()), (0, 4, 8, 32, 40, 48));
        assert_eq!((offset_of!(Api, abi_version), offset_of!(Api, size), offset_of!(Api, handle), offset_of!(Api, host_version), offset_of!(Api, log)), (0, 4, 8, 16, 24));
        // 25 functions from log to ground_z, 8 bytes each
        assert_eq!(offset_of!(Api, ground_z), 24 + 24 * 8);
        assert_eq!(size_of::<Api>(), 24 + 25 * 8);
        assert_eq!(size_of::<Option<ShutdownFn>>(), 8, "a null pointer is None");
        // 1.1: six more functions, nearby last
        assert_eq!((offset_of!(Api11, spawn_ped), offset_of!(Api11, nearby), size_of::<Api11>()), (24 + 25 * 8, 24 + 30 * 8, 24 + 31 * 8));
        assert_eq!((offset_of!(Nearby, handle), offset_of!(Nearby, model), offset_of!(Nearby, pos), offset_of!(Nearby, dist), size_of::<Nearby>()), (0, 16, 24, 36, 40));
    }

    /// The plugin's copy against the host's own source, when WS_PLUGIN_RS names a worldsmith
    /// core/src/plugin.rs: every struct the plugin shares is a prefix of the host's, field by
    /// field, and every constant both define has the same value.
    #[test]
    fn copy_matches_the_host_source() {
        let Ok(path) = std::env::var("WS_PLUGIN_RS") else {
            eprintln!("WS_PLUGIN_RS not set: host source comparison skipped");
            return;
        };
        let host = std::fs::read_to_string(&path).expect("WS_PLUGIN_RS readable");
        let mine = include_str!("ws_api.rs");
        for name in ["Str", "Frame", "Player", "PluginInfo", "Api", "Nearby"] {
            let (h, m) = (fields(&host, name), fields(mine, name));
            assert!(!m.is_empty() && h.len() >= m.len(), "{name}: host has {} fields, plugin {}", h.len(), m.len());
            assert_eq!(&h[..m.len()], &m[..], "{name} differs from the host");
            if name != "Api" {
                assert_eq!(h.len(), m.len(), "{name} must match the host exactly");
            }
        }
        // the 1.1 part: the host's next fields after the 1.0 ones
        let (h, base, ext) = (fields(&host, "Api"), fields(mine, "Api").len(), fields(mine, "Api11"));
        assert_eq!(ext[0], "pub base: Api,");
        assert_eq!(&h[base..base + ext.len() - 1], &ext[1..], "Api11 differs from the host's 1.1 fields");
        for (k, v) in consts(mine) {
            if k == "ABI_MINOR" || k == "ABI_VERSION" {
                continue;
            }
            if let Some((_, hv)) = consts(&host).into_iter().find(|(hk, _)| *hk == k) {
                assert_eq!(hv, v, "constant {k}");
            }
        }
        let host_minor: u32 = consts(&host).into_iter().find(|(k, _)| k == "ABI_MINOR").map(|(_, v)| v.parse().unwrap()).unwrap();
        assert!(compatible_with_host(ABI_MAJOR << 16 | host_minor), "a host at 1.{host_minor} accepts this plugin");
    }

    fn compatible_with_host(host_version: u32) -> bool {
        refusal(host_version, u32::MAX).is_none()
    }

    /// `pub name: type,` lines of `pub struct name {`, whitespace and comments dropped.
    fn fields(src: &str, name: &str) -> Vec<String> {
        let head = format!("pub struct {name} {{");
        let Some(at) = src.find(&head) else { return Vec::new() };
        src[at + head.len()..]
            .lines()
            .map(str::trim)
            .take_while(|l| *l != "}")
            .filter(|l| l.starts_with("pub "))
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    }

    fn consts(src: &str) -> Vec<(String, String)> {
        src.lines()
            .map(str::trim)
            .filter_map(|l| l.strip_prefix("pub const "))
            .filter_map(|l| {
                let (k, rest) = l.split_once(':')?;
                let v = rest.split_once('=')?.1.trim().trim_end_matches(';').trim();
                Some((k.trim().to_string(), v.to_string()))
            })
            .collect()
    }

    #[test]
    fn version_negotiation() {
        assert!(refusal(ABI_VERSION, size_of::<Api>() as u32).is_none());
        assert!(refusal(1 << 16 | 9, 400).is_none(), "a 1.9 host (larger table) is fine");
        assert!(refusal(2 << 16, 400).unwrap().contains("2.0"));
        assert!(refusal(0, 400).is_some());
        assert!(refusal(ABI_VERSION, 64).unwrap().contains("64 bytes"));
        assert!(!install(std::ptr::null(), "test"));
    }

    #[test]
    fn refusing_logs_through_a_same_major_host() {
        use std::sync::Mutex;
        static SEEN: Mutex<String> = Mutex::new(String::new());
        unsafe extern "C" fn log(_h: *mut c_void, t: Str) {
            *SEEN.lock().unwrap() = unsafe { t.to_string_lossy() };
        }
        // only the head of a table: an old or broken host whose table is too short
        #[repr(C)]
        struct Head {
            abi_version: u32,
            size: u32,
            handle: *mut c_void,
            host_version: *const c_char,
            log: unsafe extern "C" fn(*mut c_void, Str),
        }
        let head = Head { abi_version: ABI_VERSION, size: size_of::<Head>() as u32, handle: std::ptr::null_mut(), host_version: std::ptr::null(), log };
        assert!(!install(&head as *const Head as *const Api, "Test plugin"));
        let seen = SEEN.lock().unwrap().clone();
        assert!(seen.starts_with("Test plugin not loaded") && seen.contains("bytes"), "{seen}");
        // another major: not called at all
        SEEN.lock().unwrap().clear();
        let other = Head { abi_version: 2 << 16, ..head };
        assert!(!install(&other as *const Head as *const Api, "Test plugin"));
        assert!(SEEN.lock().unwrap().is_empty());
    }

    #[test]
    fn ledger_gives_the_game_its_key_ups() {
        let l = KeyLedger::new();
        let open = std::cell::Cell::new(false);
        let h = |_: u32, _: bool| open.get();
        // closed: W down goes to the game
        assert!(!l.filter(0x57, true, || h(0x57, true)));
        open.set(true);
        // open: other keys are taken, W up still goes to the game
        assert!(l.filter(0x41, true, || h(0x41, true)));
        assert!(l.filter(0x41, false, || h(0x41, false)));
        assert!(!l.filter(0x57, false, || h(0x57, false)));
        // a second W up (already handed over) is the overlay's
        assert!(l.filter(0x57, false, || h(0x57, false)));
        // focus lost: forgotten
        open.set(false);
        assert!(!l.filter(0x44, true, || h(0x44, true)));
        l.clear();
        open.set(true);
        assert!(l.filter(0x44, false, || h(0x44, false)));
        assert!(!l.filter(0x1ff, true, || false), "out of range keys do not panic");
    }

    #[test]
    fn focus_watch_fires_once_per_loss() {
        let f = FocusWatch::new();
        assert!(!f.lost(0));
        assert!(!f.lost(UI_GAME_FOCUSED));
        assert!(f.lost(0));
        assert!(!f.lost(0));
        assert!(!f.lost(UI_GAME_FOCUSED | UI_MENU_OPEN));
        assert!(f.lost(UI_MENU_OPEN));
    }

    #[test]
    fn capped_reads() {
        let dir = scratch_dir().join(format!("ws_api_capped_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.txt");
        assert_eq!(read_capped(&p, 10), Ok(None));
        std::fs::write(&p, b"hello \xff").unwrap();
        assert_eq!(read_capped(&p, 100).unwrap().unwrap().len(), "hello \u{fffd}".len());
        assert!(read_capped(&p, 3).unwrap_err().contains("more than"));
        assert!(read_capped(&dir, 100).is_err(), "a folder is not a file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
