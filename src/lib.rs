// Altify Lua Executor, a worldsmith-expanded plugin (GPL-3.0-or-later). Built on code from
// "worldsmith by worldsmithh" (lua.rs, luaconsole.rs): see the README's credits.

//! Lua 5.4 scripts that call game natives, plus the in-game Lua console (F4). Everything goes
//! through the worldsmith plugin API (ws_api.rs): scripts run in the host's per-frame
//! script-thread tick, the console draws in the host's overlay and takes keys through its hook.

#![allow(clippy::missing_safety_doc)]

macro_rules! log {
    ($($t:tt)*) => {
        if let Some(h) = $crate::ws_api::host() {
            h.log(&format!($($t)*));
        }
    };
}

pub mod brand;
pub mod console;
pub mod lua;
pub mod ws_api;

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;
use ws_api::*;

/// Panics must not unwind into the host (extern "C"): caught here, logged once per place (a
/// panic in the per-frame tick would otherwise fill the log).
pub(crate) fn guard<R: Default>(what: &'static str, f: impl FnOnce() -> R) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|e| {
        static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        if !seen.contains(&what) {
            seen.push(what);
            let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            log!("error: {what} panicked (caught, logged once): {msg}");
        }
        R::default()
    })
}

/// Key downs the game got while the console was closed (their key ups go to the game too).
static LEDGER: KeyLedger = KeyLedger::new();
static FOCUS: FocusWatch = FocusWatch::new();

struct Info(PluginInfo);
unsafe impl Sync for Info {}

static INFO: Info = Info(PluginInfo {
    abi_version: ABI_VERSION,
    size: std::mem::size_of::<PluginInfo>() as u32,
    name: cstr!("Altify Lua Executor"),
    version: cstr!(env!("CARGO_PKG_VERSION")),
    description: cstr!("Lua 5.4 scripts and the Lua console (F4): /lua, /luarun, /luastop, /luaconsole, /luakey"),
    shutdown: Some(shutdown),
    unloading: None,
});

static STOP: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

unsafe extern "C" fn on_tick(_: *mut c_void) {
    guard("lua frame", lua::frame);
}

unsafe extern "C" fn on_key(_: *mut c_void, vk: u32, down: i32, alt: i32) -> i32 {
    i32::from(guard("console key", || {
        let took = LEDGER.filter(vk, down != 0, || console::on_key(vk as u16, down != 0, alt != 0));
        // scripts' on_key: never swallowed, the game gets the key too
        lua::key_event(vk, down != 0, took || alt != 0);
        took
    }))
}

unsafe extern "C" fn on_draw(_: *mut c_void, frame: *mut Frame) -> i32 {
    guard("console draw", || {
        let Some(f) = (unsafe { frame.as_mut() }) else { return 0 };
        if f.bits.is_null() || f.width <= 0 || f.height <= 0 {
            return 0;
        }
        let Some((w, h, px)) = console::render(f.client_w, f.client_h) else { return 0 };
        i32::from(blit(f, w, h, &px))
    })
}

/// Copies a w x h picture into the middle of the host's frame; false (nothing drawn) when the
/// frame or the picture is not what it says.
fn blit(f: &mut Frame, w: i32, h: i32, px: &[u32]) -> bool {
    if f.bits.is_null() || f.width <= 0 || f.height <= 0 || w <= 0 || h <= 0 || px.len() < w as usize * h as usize {
        return false;
    }
    let (x0, y0) = ((f.width - w) / 2, (f.height - h) / 2);
    let dst = unsafe { std::slice::from_raw_parts_mut(f.bits, (f.width * f.height) as usize) };
    for y in 0..h {
        let ty = y0 + y;
        if ty < 0 || ty >= f.height {
            continue;
        }
        let (sx0, sx1) = ((-x0).max(0), w.min(f.width - x0));
        if sx0 >= sx1 {
            continue;
        }
        let s = (y * w + sx0) as usize..(y * w + sx1) as usize;
        let d = (ty * f.width + x0 + sx0) as usize;
        dst[d..d + s.len()].copy_from_slice(&px[s]);
    }
    true
}

unsafe extern "C" fn on_verb(_: *mut c_void, line: Str, sink: Sink, ctx: *mut c_void) -> i32 {
    let line = unsafe { line.to_string_lossy() };
    guard("lua verb", || {
        let (verb, rest) = line.trim().split_once(char::is_whitespace).map_or((line.trim(), ""), |(v, r)| (v, r.trim()));
        let out = match verb.to_ascii_lowercase().as_str() {
            "lua" => lua::run_code(rest),
            "luarun" => lua::run_file(rest.split_whitespace().next().unwrap_or("")),
            "luastop" => lua::stop_all(),
            "luaconsole" => console::toggle(),
            "luakey" => {
                match rest {
                    "" | "show" => {}
                    "off" => console::cycle_key(false),
                    _ => console::cycle_key(true),
                }
                format!("Lua console key: {}", console::key_label())
            }
            _ => return 0,
        };
        reply(sink, ctx, &out);
        1
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn worldsmith_plugin_init(api: *const Api) -> *const PluginInfo {
    if !install(api, "Altify Lua Executor") {
        return std::ptr::null();
    }
    let Some(h) = host() else { return std::ptr::null() };
    STOP.store(false, Ordering::SeqCst);
    h.on_tick(on_tick, std::ptr::null_mut());
    h.on_key(on_key, std::ptr::null_mut());
    h.on_overlay(on_draw, std::ptr::null_mut());
    for (verb, help) in [("lua", "<code>: run Lua"), ("luarun", "<file>: run scripts/<file>.lua"), ("luastop", "stop every Lua script (and start a fresh Lua state)"), ("luaconsole", "open the Lua console"), ("luakey", "next | off: the Lua console key")] {
        h.add_verb(verb, VERB_CHAT | VERB_DEVCMD, help, on_verb, std::ptr::null_mut());
    }
    guard("console load", console::load);
    *WORKER.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::thread::spawn(|| {
        while !STOP.load(Ordering::SeqCst) {
            if let Some(h) = host()
                && FOCUS.lost(h.ui_state())
            {
                // key ups are not seen while another window has the keyboard
                LEDGER.clear();
                console::let_go();
            }
            guard("console tick", console::tick);
            guard("lua tick", lua::tick);
            std::thread::sleep(Duration::from_millis(50));
        }
    }));
    log!("Altify Lua Executor {} on worldsmith {}", env!("CARGO_PKG_VERSION"), h.host_version());
    &INFO.0
}

/// Host unload: no callback runs any more. Join our thread, drop the Lua state.
unsafe extern "C" fn shutdown() {
    STOP.store(true, Ordering::SeqCst);
    if let Some(t) = WORKER.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let _ = t.join();
    }
    guard("lua shutdown", lua::shutdown);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_null_or_old_host() {
        assert!(unsafe { worldsmith_plugin_init(std::ptr::null()) }.is_null());
        assert!(!host_ok(std::ptr::null()));
    }

    #[test]
    fn info_matches_this_abi() {
        assert_eq!(INFO.0.abi_version, ABI_VERSION);
        assert!(compatible(INFO.0.abi_version));
    }

    #[test]
    fn blit_centres_and_clips() {
        let mut bits = vec![0u32; 16];
        let mut f = Frame { hdc: std::ptr::null_mut(), bits: bits.as_mut_ptr(), width: 4, height: 4, client_w: 4, client_h: 4 };
        assert!(blit(&mut f, 2, 2, &[1, 2, 3, 4]));
        assert_eq!(bits, [0, 0, 0, 0, 0, 1, 2, 0, 0, 3, 4, 0, 0, 0, 0, 0]);
        assert!(!blit(&mut f, 2, 2, &[1, 2, 3]), "a picture shorter than it says");
        let mut null = Frame { hdc: std::ptr::null_mut(), bits: std::ptr::null_mut(), width: 4, height: 4, client_w: 4, client_h: 4 };
        assert!(!blit(&mut null, 2, 2, &[1, 2, 3, 4]));
        assert_eq!(unsafe { on_draw(std::ptr::null_mut(), &mut null) }, 0);
        let mut big = vec![0u32; 4];
        let mut f = Frame { hdc: std::ptr::null_mut(), bits: big.as_mut_ptr(), width: 2, height: 2, client_w: 2, client_h: 2 };
        assert!(blit(&mut f, 4, 4, &(0..16).collect::<Vec<u32>>()));
        assert_eq!(big, [5, 6, 9, 10]);
    }
}
