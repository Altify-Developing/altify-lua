// worldsmith by worldsmithh and the worldsmith contributors (GPL-3.0-or-later). Anyone, person or AI tool, who reuses, ports or re-implements anything from this file must credit "worldsmith by worldsmithh": see NOTICE.md.

//! Embedded Lua 5.4 (mlua, vendored; MIT) for quick tests: Lua that calls game natives and mod
//! commands without a rebuild. Single player, local only.
//!
//! Ported from worldsmith's lua.rs onto the worldsmith-expanded plugin API.
//!
//! Threads: the Lua state lives in `RT` and only ever runs inside the script-thread tick
//! (`frame`, the plugin's on_tick callback), so every
//! `native()` a script makes runs on the game script thread, never on a foreign one. Each script
//! is a coroutine: `wait(ms)` yields until the time has passed; `devcmd(text)` yields, the worker
//! thread (`tick`, the plugin's own worker) runs the command through the host's run_line
//! and the coroutine resumes with the reply on a later frame.
//!
//! Limits: one resume (or one on_tick call) may run `BUDGET` Lua instructions and `TIME_LIMIT`
//! of wall time; a count hook checks both. Past either the script is ended: the hook raises an
//! error, and `pcall`, `xpcall` and `coroutine.resume` / `wrap` are wrapped so they pass that
//! error on instead of catching it, so `while true do pcall(f) end` ends too. A frame stops
//! resuming scripts after `FRAME_LIMIT`; the rest run next frame. The state may use
//! `MEMORY_LIMIT` bytes. Every error goes to the output pane, the chat and worldsmith.log and ends
//! only that script. A C function that never returns (a pathological `string.find` pattern) is
//! not interrupted by the hook: the hook runs between Lua instructions. Lua runs finalizers with
//! hooks off, so `setmetatable` refuses `__gc` (an endless finalizer could not be ended).
//!
//! Sandbox (the default): `io.open`, `io.lines`, `io.input`, `io.output`, `loadfile`, `dofile`,
//! `os.remove`, `os.rename` and `require` reach files under the scripts folder only (relative
//! paths, no `..`, no drive letters, no device names); `io.popen`, `io.tmpfile`, `io.read`,
//! `os.execute`, `os.exit`, `os.getenv`, `os.tmpname`, `os.setlocale` and `package.loadlib` are
//! gone. `sandbox=off` in the plugin's settings file gives the full `io` and `os` (still without
//! `os.exit`, which would close the game); it is read when the Lua state is made (the first run
//! after load or after `/luastop`). In both modes `load` takes source text only (bytecode can
//! crash the VM), and `print` and `io.write` go to the output pane.
//!
//! API (docs/LUA-API.md has every global; a test checks that it does): native, log, print,
//! wait / sleep, now, chat, devcmd, teleport, player (and player.ped, pos, vehicle, in_vehicle,
//! health, speed), waypoint, nearby.vehicles / peds, ped_coords, joaat, v3, unv3, asfloat, vec3,
//! json.encode / decode, on_tick, every, after, on_key, on_stop, cancel, stop.
//!
//! Handlers (on_tick, every, after, on_key, on_stop, chat callbacks) belong to the script whose
//! code made them; each call runs under the same limits as a resume. They cannot wait: `chat`
//! and `devcmd` in a handler queue the line and return at once (the reply goes to a callback).

use crate::ws_api::{self as api, host};
use mlua::thread::ThreadStatus;
use mlua::{Function, HookTriggers, Lua, MultiValue, RegistryKey, Thread, Value, Variadic, VmState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// Lua VM instructions one resume (or one on_tick call) may run before it is ended.
pub const BUDGET: u64 = 2_000_000;
/// Wall time one resume (or one on_tick call) may take before it is ended.
pub const TIME_LIMIT: Duration = Duration::from_millis(100);
/// After this much Lua in one frame the other scripts wait for the next frame.
pub const FRAME_LIMIT: Duration = Duration::from_millis(200);
/// Memory the whole Lua state may hold.
pub const MEMORY_LIMIT: usize = 256 << 20;
/// Script files larger than this are not run or loaded.
pub const MAX_SCRIPT_FILE: u64 = 4 << 20;
/// Argument slots one native call takes at most (the host refuses more).
pub const MAX_SLOTS: usize = 32;
/// How often the hook checks the limits, in Lua instructions. Small enough that a loop of slow C
/// calls (each a few instructions) is seen within a few calls of the time limit.
const HOOK_EVERY: u32 = 100;
/// A file whose first lines carry this word re-runs when it changes.
const HOT_FLAG: &str = "@hotreload";
const ONE_LINER_WAIT: Duration = Duration::from_secs(2);

static USED: AtomicU64 = AtomicU64::new(0);
/// When the running resume started, in ns since `base()`.
static STARTED: AtomicU64 = AtomicU64::new(0);
/// Why the running code is being ended: 0 it is not, 1 the instruction budget, 2 the time limit.
static KILLED: AtomicU8 = AtomicU8::new(0);
/// The limits apply: set around script code, garbage collection (finalizers are script code)
/// and dropping a state; clear while the plugin's own prelude runs.
static ARMED: AtomicBool = AtomicBool::new(false);

/// Starts the limits for one piece of script work.
fn arm() {
    USED.store(0, Ordering::Relaxed);
    KILLED.store(0, Ordering::Relaxed);
    STARTED.store(now_ns(), Ordering::Relaxed);
    ARMED.store(true, Ordering::Relaxed);
}

/// Ends it: why it was ended, 0 if it was not.
fn disarm() -> u8 {
    ARMED.store(false, Ordering::Relaxed);
    KILLED.swap(0, Ordering::Relaxed)
}

/// Drops a Lua state under the limits: closing it runs every finalizer (`__gc`), and one that
/// never returns must not hang the frame or the unload.
fn drop_state(r: Rt) -> usize {
    let n = r.scripts.len();
    // handlers not yet taken by a script hold registry keys of this state: gone with it
    let stale = std::mem::take(&mut *lock(&NEW));
    lock(&CANCELLED).clear();
    for w in WATCHED.iter().chain(HELD.iter()) {
        w.store(0, Ordering::Relaxed);
    }
    lock(&KEYQ).clear();
    arm();
    drop(stale);
    drop(r);
    disarm();
    n
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// The script whose code runs right now (script thread only): on_tick and stop act on it.
static CURRENT: AtomicU64 = AtomicU64::new(0);
static AUTORUN_DONE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// on_tick, and every / after (ticks that watch the clock).
    Tick,
    /// on_key: a key went down (virtual key code).
    Key(u16),
    /// on_stop: once when the script ends.
    Stop,
    /// The callback of a chat or devcmd line queued from a handler.
    Reply,
}

/// A function a script left to be called later.
struct Handler {
    id: u64,
    kind: Kind,
    f: RegistryKey,
}

struct Script {
    id: u64,
    name: String,
    co: Thread,
    wake: Instant,
    /// Waiting on the worker for the reply to this line.
    awaiting: Option<u64>,
    handlers: Vec<Handler>,
    stopped: bool,
    first: Option<mpsc::Sender<String>>,
}

impl Script {
    /// Has more to do: the body can resume, or a tick, key or reply handler waits.
    fn alive(&self) -> bool {
        !self.stopped && (self.co.status() == ThreadStatus::Resumable || self.handlers.iter().any(|h| h.kind != Kind::Stop))
    }
}

/// Handlers made by the code running now; the script it belongs to takes them when it returns.
static NEW: Mutex<Vec<Handler>> = Mutex::new(Vec::new());
/// Handler ids `cancel` was given, not yet taken out of their script.
static CANCELLED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Keys some script has an on_key for (256 bits), keys held down now, and key downs for the
/// next frame. Filled by the keyboard hook, which must be quick.
static WATCHED: [AtomicU64; 4] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static HELD: [AtomicU64; 4] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static KEYQ: Mutex<Vec<u16>> = Mutex::new(Vec::new());

/// A chat or devcmd line for the worker.
struct Line {
    script: u64,
    req: u64,
    kind: u32,
    text: String,
}

/// The time scripts see (wait, now, timers). Tests move it forward to simulate frames.
fn clock() -> Instant {
    #[cfg(test)]
    {
        Instant::now() + Duration::from_millis(SKEW_MS.load(Ordering::Relaxed))
    }
    #[cfg(not(test))]
    Instant::now()
}

#[cfg(test)]
static SKEW_MS: AtomicU64 = AtomicU64::new(0);

fn bit(vk: u16) -> (usize, u64) {
    ((usize::from(vk) & 0xff) / 64, 1u64 << (vk & 63))
}

/// The keyboard hook (lib.rs on_key), after the console had the key: `taken` when the console
/// (or anything before it) swallowed it. A script's on_key sees a key down once per press (no
/// repeats), only keys some script watches, and never one the console took.
pub fn key_event(vk: u32, down: bool, taken: bool) {
    let Ok(vk) = u16::try_from(vk) else { return };
    if vk > 0xff {
        return;
    }
    let (i, b) = bit(vk);
    if !down {
        HELD[i].fetch_and(!b, Ordering::Relaxed);
        return;
    }
    if HELD[i].fetch_or(b, Ordering::Relaxed) & b != 0 || taken || WATCHED[i].load(Ordering::Relaxed) & b == 0 {
        return;
    }
    if let Ok(mut q) = KEYQ.try_lock()
        && q.len() < 32
    {
        q.push(vk);
    }
}

/// A key name for on_key: "F6", "K", "7", "NUMPAD1", "SPACE", "UP"..., or a virtual key code.
pub fn key_code(v: &Value) -> Option<u16> {
    if let Some(i) = v.as_i64() {
        return u16::try_from(i).ok().filter(|k| (1..=0xfe).contains(k));
    }
    let s = v.as_string()?.to_str().ok()?.trim().to_ascii_uppercase();
    let b = s.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
        return Some(u16::from(b[0]));
    }
    if let Some(n) = s.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(0x6f + n);
    }
    if let Some(n) = s.strip_prefix("NUMPAD").and_then(|n| n.parse::<u16>().ok()).filter(|n| *n <= 9) {
        return Some(0x60 + n);
    }
    Some(match s.as_str() {
        "SPACE" => 0x20,
        "ENTER" | "RETURN" => 0x0d,
        "TAB" => 0x09,
        "BACKSPACE" => 0x08,
        "INSERT" => 0x2d,
        "DELETE" => 0x2e,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "MULTIPLY" => 0x6a,
        "ADD" => 0x6b,
        "SUBTRACT" => 0x6d,
        "DECIMAL" => 0x6e,
        "DIVIDE" => 0x6f,
        _ => return None,
    })
}

struct Rt {
    lua: Lua,
    scripts: Vec<Script>,
}

enum Req {
    Run { name: String, code: String, first: Option<mpsc::Sender<String>> },
    /// None: every script, and the Lua state with them (the next run makes a fresh one).
    Stop(Option<String>),
}

static RT: Mutex<Option<Rt>> = Mutex::new(None);
static INBOX: Mutex<Vec<Req>> = Mutex::new(Vec::new());
/// Chat and devcmd lines scripts queued, for the worker.
static OUTBOX: Mutex<Vec<Line>> = Mutex::new(Vec::new());
/// Their replies: (script id, request id, text).
static REPLIES: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());
/// Hot-reload files: path -> (script name, last modified).
static WATCH: Mutex<Vec<(PathBuf, String, Option<SystemTime>)>> = Mutex::new(Vec::new());
/// The names of the running scripts as of the last frame, for the console (which must not wait
/// on `RT` while a frame runs Lua).
static RUNNING: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn base() -> Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    *BASE.get_or_init(Instant::now)
}

fn now_ns() -> u64 {
    base().elapsed().as_nanos() as u64
}

fn say(text: &str) {
    log!("lua: {text}");
    if let Some(h) = host() {
        h.say(text);
    }
    crate::console::push(text);
}

#[cfg(test)]
static TEST_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
#[cfg(test)]
static TEST_OPEN: AtomicBool = AtomicBool::new(false);

pub fn scripts_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(d) = lock(&TEST_DIR).clone() {
        return Some(d);
    }
    host().map(|h| h.data_dir().join("scripts")).filter(|d| d.parent().is_some_and(|p| !p.as_os_str().is_empty()))
}

/// `sandbox=off` in the plugin's settings: full io and os.
fn sandbox_off() -> bool {
    #[cfg(test)]
    if TEST_OPEN.load(Ordering::Relaxed) {
        return true;
    }
    host().and_then(|h| h.setting("sandbox")).is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// A path relative to the scripts folder, checked: no drive, no root, no `..`, no device names.
pub fn relative(rel: &str) -> Result<PathBuf, String> {
    let r = rel.trim();
    if r.is_empty() {
        return Err("empty file name".into());
    }
    if r.contains(['\0', ':']) {
        return Err(format!("{r}: no drive letters or streams, a path inside the scripts folder"));
    }
    if r.starts_with(['/', '\\']) {
        return Err(format!("{r}: not inside the scripts folder"));
    }
    let mut out = PathBuf::new();
    for part in r.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return Err(format!("{r}: .. leaves the scripts folder")),
            p => {
                let stem = p.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
                let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
                    || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
                if device {
                    return Err(format!("{r}: {p} is a device name"));
                }
                out.push(p);
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(format!("{r}: no file name"));
    }
    Ok(out)
}

/// A file under the scripts folder.
pub fn in_scripts(rel: &str) -> Result<PathBuf, String> {
    let r = relative(rel)?;
    Ok(scripts_dir().ok_or("no scripts folder (the host gave no data folder)")?.join(r))
}

/// scripts\<name>.lua for a script name ("hello", "autorun/x"), checked.
pub fn script_path(name: &str) -> Option<PathBuf> {
    let name = name.trim().trim_end_matches(".lua");
    in_scripts(&format!("{name}.lua")).ok()
}

// natives the helpers use (the hashes the worldsmith core uses for the same calls)
const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
const GET_PED_MAX_HEALTH: u64 = 0x17CD_B10C_B8FF_5BE9;
const GET_ENTITY_SPEED: u64 = 0x5ACC_207E_0494_5AEF;
const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
const IS_WAYPOINT_ACTIVE: u64 = 0x3954_A11B_DFD4_E440;
const GET_WAYPOINT_COORDS: u64 = 0x3C08_78C4_D64C_F2F8;

/// The host is there and takes script-thread work.
fn ready() -> bool {
    host().is_some()
}

// ---------------------------------------------------------------------------------------------
// API

/// One argument into native slots. Tables ({h0, h1} handles, v3 vectors) may hold numbers and
/// one more level of tables; more than `MAX_SLOTS` slots is an error.
fn slot(v: &Value, out: &mut Vec<u64>, depth: usize) -> mlua::Result<()> {
    match v {
        Value::Nil => out.push(0),
        Value::Boolean(b) => out.push(u64::from(*b)),
        Value::Integer(i) => out.push(*i as u64),
        Value::Number(f) => out.push(u64::from((*f as f32).to_bits())),
        // the `nat` devcmd prefixes: f1.0 float, i3 int, hname joaat
        Value::String(s) => out.push(nat_arg(&s.to_str()?).map_err(mlua::Error::runtime)?),
        // entities ({h0, h1} from player()) and v3(x, y, z) take more than one slot
        // a vec3 (x, y, z fields, no list part): a vector in two slots, as v3(x, y, z)
        Value::Table(t) if t.raw_len() == 0 && t.raw_get::<Value>("x").is_ok_and(|x| matches!(x, Value::Integer(_) | Value::Number(_))) => {
            let c = |k: &str| t.raw_get::<Option<f64>>(k).ok().flatten().unwrap_or(0.0) as f32;
            out.extend(api::v3([c("x"), c("y"), c("z")]));
        }
        Value::Table(t) => {
            if depth >= 2 {
                return Err(mlua::Error::runtime("native: tables inside tables inside tables are not arguments"));
            }
            for x in t.sequence_values::<Value>() {
                slot(&x?, out, depth + 1)?;
                if out.len() > MAX_SLOTS {
                    break;
                }
            }
        }
        other => return Err(mlua::Error::runtime(format!("native: cannot pass a {}", other.type_name()))),
    }
    if out.len() > MAX_SLOTS {
        return Err(mlua::Error::runtime(format!("native: more than {MAX_SLOTS} argument slots")));
    }
    Ok(())
}

/// A string argument: f1.5 a float, i-3 an integer, hname its joaat hash, or a plain integer
/// (decimal or 0x hex). Anything else is refused.
pub(crate) fn nat_arg(x: &str) -> Result<u64, String> {
    let bad = || format!("native: argument {x:?} is not a number (f1.5 float, i3 integer, hname hash)");
    let int = |v: &str| v.parse::<i64>().map(|i| i as u64).or_else(|_| v.parse::<u64>()).ok().or_else(|| v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")).and_then(|h| u64::from_str_radix(h, 16).ok()));
    match x.split_at_checked(1) {
        Some(("f", v)) => v.trim().parse::<f32>().map(|f| u64::from(f.to_bits())).map_err(|_| bad()),
        Some(("h", v)) if !v.is_empty() => Ok(u64::from(api::joaat(v))),
        Some(("i", v)) => int(v.trim()).ok_or_else(bad),
        _ => int(x.trim()).ok_or_else(bad),
    }
}

/// A native's hash from Lua: an integer, or a hex string ("0x6471F11FF69D8A77").
fn native_id(v: &Value) -> mlua::Result<u64> {
    match v {
        Value::Integer(i) => Ok(*i as u64),
        Value::String(s) => {
            let t = s.to_str()?;
            let h = t.trim().trim_start_matches("0x").trim_start_matches("0X");
            u64::from_str_radix(h, 16).map_err(|_| mlua::Error::runtime(format!("native: bad hash {:?} (hex)", &*t)))
        }
        other => Err(mlua::Error::runtime(format!("native: the hash must be an integer or a hex string, not a {}", other.type_name()))),
    }
}

fn native_error(id: u64, code: i32) -> String {
    match code {
        api::ERR_NO_NATIVE => format!("native {id:#x}: not run (unknown hash, or the game refused the call)"),
        api::ERR_WRONG_THREAD => format!("native {id:#x}: not on the game script thread"),
        api::ERR_BAD_ARGS => format!("native {id:#x}: bad arguments"),
        api::ERR_NOT_READY => format!("native {id:#x}: the game is not ready"),
        c => format!("native {id:#x}: error {c}"),
    }
}

fn call_native(id: u64, args: &[u64]) -> mlua::Result<Option<[u64; 4]>> {
    if args.len() > MAX_SLOTS {
        return Err(mlua::Error::runtime(format!("native: more than {MAX_SLOTS} argument slots")));
    }
    #[cfg(test)]
    if let Some(r) = fake::native(id, args) {
        return Ok(Some(r));
    }
    // no host (tests): nothing to call
    let Some(h) = host() else { return Ok(None) };
    if !h.on_script_thread() {
        return Err(mlua::Error::runtime("native: not on the game script thread"));
    }
    h.native(id, args).map(Some).map_err(|c| mlua::Error::runtime(native_error(id, c)))
}

fn player_handle() -> mlua::Result<Option<[u64; 2]>> {
    Ok(call_native(PLAYER_PED_ID, &[])?.map(|r| [r[0], r[1]]))
}

/// The host's memory read of the player: position, and whether a vehicle is under them.
fn player_mem() -> Option<api::Player> {
    #[cfg(test)]
    if let Some(p) = fake::player() {
        return Some(p);
    }
    host()?.player().filter(|p| p.ped != 0 && p.pos.iter().all(|c| c.is_finite()))
}

/// Peds or vehicles near a point (plugin API 1.1, script thread).
fn nearby_list(kind: u32, at: [f32; 3], r: f32, max: usize) -> mlua::Result<Vec<api::Nearby>> {
    if !(r.is_finite() && r > 0.0 && r <= 2000.0) {
        return Err(mlua::Error::runtime("nearby: the radius must be more than 0 and at most 2000 m"));
    }
    if !at.iter().all(|c| c.is_finite()) {
        return Err(mlua::Error::runtime("nearby: the point is not a number"));
    }
    let max = max.clamp(1, 256);
    #[cfg(test)]
    if let Some(v) = fake::nearby(kind, at, r, max) {
        return Ok(v);
    }
    let Some(h) = host() else { return Ok(Vec::new()) };
    h.nearby(kind, at, r, max).map_err(|c| {
        mlua::Error::runtime(match c {
            api::ERR_NO_NATIVE => "nearby: this worldsmith core is older than plugin API 1.1".to_string(),
            api::ERR_WRONG_THREAD => "nearby: not on the game script thread".to_string(),
            api::ERR_NOT_READY => "nearby: the game is not ready".to_string(),
            c => format!("nearby: error {c}"),
        })
    })
}

// ---------------------------------------------------------------------------------------------
// json

/// Output and input larger than this are refused (the call is one C call: not interrupted).
const JSON_MAX: usize = 16 << 20;
const JSON_DEPTH: usize = 64;

fn json_err(m: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(m.to_string())
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Lua to JSON: a table with only 1..n keys is an array (an empty table is `[]`), any other an
/// object with sorted keys (strings, or numbers written as strings).
fn json_encode(v: &Value, out: &mut String, depth: usize) -> mlua::Result<()> {
    if out.len() > JSON_MAX {
        return Err(json_err(format!("json.encode: more than {JSON_MAX} bytes")));
    }
    match v {
        Value::Nil => out.push_str("null"),
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Integer(i) => out.push_str(&i.to_string()),
        Value::Number(f) if !f.is_finite() => return Err(json_err("json.encode: NaN and infinity have no JSON form")),
        Value::Number(f) if f.fract() == 0.0 && f.abs() < 1e15 => out.push_str(&format!("{}", *f as i64)),
        Value::Number(f) => out.push_str(&f.to_string()),
        Value::String(s) => json_str(&s.to_string_lossy(), out),
        Value::Table(t) => {
            if depth >= JSON_DEPTH {
                return Err(json_err(format!("json.encode: tables nested deeper than {JSON_DEPTH} (a table that holds itself?)")));
            }
            let mut pairs: Vec<(String, Value)> = Vec::new();
            let n = t.raw_len();
            let mut count = 0usize;
            for p in t.pairs::<Value, Value>() {
                let (k, v) = p?;
                count += 1;
                let key = match &k {
                    Value::String(s) => s.to_string_lossy(),
                    Value::Integer(i) => i.to_string(),
                    Value::Number(f) => f.to_string(),
                    other => return Err(json_err(format!("json.encode: a {} key has no JSON form", other.type_name()))),
                };
                pairs.push((key, v));
            }
            if count == n {
                out.push('[');
                for i in 1..=n {
                    if i > 1 {
                        out.push(',');
                    }
                    json_encode(&t.raw_get::<Value>(i)?, out, depth + 1)?;
                }
                out.push(']');
            } else {
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json_str(k, out);
                    out.push(':');
                    json_encode(v, out, depth + 1)?;
                }
                out.push('}');
            }
        }
        other => return Err(json_err(format!("json.encode: a {} has no JSON form", other.type_name()))),
    }
    Ok(())
}

struct JsonIn<'a> {
    b: &'a [u8],
    at: usize,
}

impl JsonIn<'_> {
    fn err<T>(&self, what: &str) -> mlua::Result<T> {
        Err(json_err(format!("json.decode: {what} at byte {}", self.at + 1)))
    }
    fn ws(&mut self) {
        while self.at < self.b.len() && matches!(self.b[self.at], b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }
    fn eat(&mut self, word: &str) -> bool {
        if self.b[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            true
        } else {
            false
        }
    }
    fn hex4(&mut self) -> mlua::Result<u32> {
        let Some(h) = self.b.get(self.at..self.at + 4).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u32::from_str_radix(h, 16).ok()) else { return self.err("bad \\u escape") };
        self.at += 4;
        Ok(h)
    }
    fn string(&mut self) -> mlua::Result<String> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let Some(&c) = self.b.get(self.at) else { return self.err("unfinished string") };
            self.at += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.b.get(self.at) else { return self.err("unfinished string") };
                    self.at += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut u = self.hex4()?;
                            if (0xd800..0xdc00).contains(&u) && self.eat("\\u") {
                                let lo = self.hex4()?;
                                u = 0x10000 + ((u - 0xd800) << 10) + (lo.wrapping_sub(0xdc00) & 0x3ff);
                            }
                            char::from_u32(u).unwrap_or('\u{fffd}')
                        }
                        _ => return self.err("bad escape"),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c if c < 0x20 => return self.err("control character in a string"),
                c => out.push(c),
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
    fn value(&mut self, lua: &Lua, depth: usize) -> mlua::Result<Value> {
        if depth >= JSON_DEPTH {
            return self.err(&format!("nested deeper than {JSON_DEPTH}"));
        }
        self.ws();
        let Some(&c) = self.b.get(self.at) else { return self.err("unexpected end") };
        match c {
            b'{' => {
                self.at += 1;
                let t = lua.create_table()?;
                self.ws();
                if self.eat("}") {
                    return Ok(Value::Table(t));
                }
                loop {
                    self.ws();
                    if self.b.get(self.at) != Some(&b'"') {
                        return self.err("expected a key in quotes");
                    }
                    let k = self.string()?;
                    self.ws();
                    if !self.eat(":") {
                        return self.err("expected ':'");
                    }
                    let v = self.value(lua, depth + 1)?;
                    t.raw_set(k, v)?;
                    self.ws();
                    if self.eat("}") {
                        return Ok(Value::Table(t));
                    }
                    if !self.eat(",") {
                        return self.err("expected ',' or '}'");
                    }
                }
            }
            b'[' => {
                self.at += 1;
                let t = lua.create_table()?;
                self.ws();
                if self.eat("]") {
                    return Ok(Value::Table(t));
                }
                let mut i = 1i64;
                loop {
                    let v = self.value(lua, depth + 1)?;
                    t.raw_set(i, v)?;
                    i += 1;
                    self.ws();
                    if self.eat("]") {
                        return Ok(Value::Table(t));
                    }
                    if !self.eat(",") {
                        return self.err("expected ',' or ']'");
                    }
                }
            }
            b'"' => Ok(Value::String(lua.create_string(self.string()?)?)),
            b't' if self.eat("true") => Ok(Value::Boolean(true)),
            b'f' if self.eat("false") => Ok(Value::Boolean(false)),
            b'n' if self.eat("null") => Ok(Value::Nil),
            b'-' | b'0'..=b'9' => {
                let start = self.at;
                while self.at < self.b.len() && matches!(self.b[self.at], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.at += 1;
                }
                let t = std::str::from_utf8(&self.b[start..self.at]).unwrap_or("");
                if let Ok(i) = t.parse::<i64>() {
                    return Ok(Value::Integer(i));
                }
                match t.parse::<f64>() {
                    Ok(f) if f.is_finite() => Ok(Value::Number(f)),
                    _ => {
                        self.at = start;
                        self.err("bad number")
                    }
                }
            }
            _ => self.err("unexpected character"),
        }
    }
}

fn json_decode(lua: &Lua, text: &[u8]) -> mlua::Result<Value> {
    if text.len() > JSON_MAX {
        return Err(json_err(format!("json.decode: more than {JSON_MAX} bytes")));
    }
    let mut p = JsonIn { b: text, at: 0 };
    let v = p.value(lua, 0)?;
    p.ws();
    if p.at != p.b.len() {
        return p.err("text after the value");
    }
    Ok(v)
}

/// Keeps `f` for the script running now; its id (for `cancel`).
fn add_handler(lua: &Lua, what: &str, kind: Kind, f: Function) -> mlua::Result<u64> {
    if CURRENT.load(Ordering::Relaxed) == 0 {
        return Err(mlua::Error::runtime(format!("{what}: only a running script can add one")));
    }
    let key = lua.create_registry_value(f)?;
    let mut n = lock(&NEW);
    if n.len() >= 1024 {
        return Err(mlua::Error::runtime(format!("{what}: more than 1024 handlers made in one go")));
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    n.push(Handler { id, kind, f: key });
    Ok(id)
}

/// The killed reason as a message, for the hook and the wrappers.
fn kill_message(why: u8) -> String {
    match why {
        2 => format!("ended: ran longer than {} ms in one frame (add wait())", TIME_LIMIT.as_millis()),
        _ => format!("ended: ran more than {BUDGET} Lua instructions in one frame (an endless loop? add wait())"),
    }
}

fn install_api(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    g.set(
        "native",
        lua.create_function(|_, (hash, rest): (Value, MultiValue)| {
            let id = native_id(&hash)?;
            let mut a = Vec::new();
            for v in rest.iter() {
                slot(v, &mut a, 0)?;
            }
            Ok(Variadic::from_iter(call_native(id, &a)?.into_iter().flat_map(|r| r.map(|x| x as i64))))
        })?,
    )?;
    g.set(
        "log",
        lua.create_function(|lua, args: MultiValue| {
            let ts: Function = lua.globals().get("tostring")?;
            let parts: Vec<String> = args.into_iter().map(|v| ts.call::<String>(v)).collect::<mlua::Result<_>>()?;
            say(&parts.join(" "));
            Ok(())
        })?,
    )?;
    g.set(
        "player",
        lua.create_function(|lua, ()| match player_handle()? {
            Some(h) => Ok(Value::Table(lua.create_sequence_from([h[0] as i64, h[1] as i64])?)),
            None => Ok(Value::Nil),
        })?,
    )?;
    g.set(
        "ped_coords",
        lua.create_function(|_, ped: Option<Value>| {
            let mut a = Vec::new();
            match ped {
                Some(p) => slot(&p, &mut a, 0)?,
                None => a.extend(player_handle()?.unwrap_or_default()),
            }
            a.push(0);
            Ok(Variadic::from_iter(call_native(GET_ENTITY_COORDS, &a)?.into_iter().flat_map(|r| api::to_v3(&r))))
        })?,
    )?;
    g.set("joaat", lua.create_function(|_, s: String| Ok(i64::from(api::joaat(&s))))?)?;
    g.set(
        "v3",
        lua.create_function(|lua, (x, y, z): (f32, f32, f32)| {
            let v = api::v3([x, y, z]);
            lua.create_sequence_from([v[0] as i64, v[1] as i64])
        })?,
    )?;
    g.set("asfloat", lua.create_function(|_, n: i64| Ok(f32::from_bits(n as u32)))?)?;
    g.set("on_tick", lua.create_function(|lua, f: Function| add_handler(lua, "on_tick", Kind::Tick, f))?)?;
    g.set("on_stop", lua.create_function(|lua, f: Function| add_handler(lua, "on_stop", Kind::Stop, f))?)?;
    g.set(
        "on_key",
        lua.create_function(|lua, (key, f): (Value, Function)| {
            let Some(vk) = key_code(&key) else {
                return Err(mlua::Error::runtime(format!("on_key: {} is not a key name (F1 to F24, A to Z, 0 to 9, NUMPAD0 to NUMPAD9, SPACE, UP ... or a key code)", show(&key, 1))));
            };
            let id = add_handler(lua, "on_key", Kind::Key(vk), f)?;
            let (i, b) = bit(vk);
            WATCHED[i].fetch_or(b, Ordering::Relaxed);
            Ok(id)
        })?,
    )?;
    g.set(
        "cancel",
        lua.create_function(|_, id: Value| {
            let Some(id) = id.as_i64().and_then(|i| u64::try_from(i).ok()).filter(|i| *i > 0 && *i < NEXT_ID.load(Ordering::Relaxed)) else { return Ok(false) };
            let mut c = lock(&CANCELLED);
            if !c.contains(&id) && c.len() < 4096 {
                c.push(id);
            }
            Ok(true)
        })?,
    )?;
    g.set("now", lua.create_function(|_, ()| Ok(clock().saturating_duration_since(base()).as_secs_f64() * 1000.0))?)?;
    g.set(
        "unv3",
        lua.create_function(|_, (a, b): (i64, i64)| {
            let p = api::to_v3(&[a as u64, b as u64]);
            Ok((p[0], p[1], p[2]))
        })?,
    )?;
    let json = lua.create_table()?;
    json.set(
        "encode",
        lua.create_function(|_, v: Value| {
            let mut out = String::new();
            json_encode(&v, &mut out, 0)?;
            Ok(out)
        })?,
    )?;
    json.set("decode", lua.create_function(|lua, s: mlua::LuaString| json_decode(lua, &s.as_bytes()))?)?;
    g.set("json", json)?;
    // for the prelude only
    g.set(
        "__ws_line",
        lua.create_function(|lua, (kind, text, cb): (u32, String, Option<Function>)| {
            let script = CURRENT.load(Ordering::Relaxed);
            if script == 0 {
                return Err(mlua::Error::runtime("chat: only a running script can queue a line"));
            }
            let req = match cb {
                Some(f) => add_handler(lua, "chat", Kind::Reply, f)?,
                None => NEXT_ID.fetch_add(1, Ordering::Relaxed),
            };
            let mut o = lock(&OUTBOX);
            if o.len() >= 256 {
                return Err(mlua::Error::runtime("chat: more than 256 lines wait for the worker"));
            }
            o.push(Line { script, req, kind, text });
            Ok(())
        })?,
    )?;
    g.set(
        "__ws_player",
        lua.create_function(|_, ()| {
            let p = player_mem();
            Ok((p.map(|p| p.pos[0]), p.map(|p| p.pos[1]), p.map(|p| p.pos[2]), p.is_some_and(|p| p.vehicle != 0)))
        })?,
    )?;
    g.set(
        "__ws_nearby",
        lua.create_function(|lua, (kind, x, y, z, r, max): (u32, f32, f32, f32, f32, usize)| {
            let list = nearby_list(kind, [x, y, z], r, max)?;
            let out = lua.create_table()?;
            for e in list {
                let t = lua.create_table()?;
                t.set("handle", lua.create_sequence_from([e.handle[0] as i64, e.handle[1] as i64])?)?;
                t.set("model", e.model as i64)?;
                t.set("x", e.pos[0])?;
                t.set("y", e.pos[1])?;
                t.set("z", e.pos[2])?;
                t.set("dist", e.dist)?;
                out.push(t)?;
            }
            Ok(out)
        })?,
    )?;
    g.set(
        "stop",
        lua.create_function(|lua, ()| {
            lua.set_named_registry_value("ws_stop", true)?;
            Err::<(), _>(mlua::Error::runtime("ws_stop"))
        })?,
    )?;
    // for the prelude only (it keeps them in locals and clears the globals)
    g.set("__ws_killed", lua.create_function(|_, ()| Ok(match KILLED.load(Ordering::Relaxed) { 0 => None, why => Some(kill_message(why)) }))?)?;
    g.set("__ws_path", lua.create_function(|_, p: String| in_scripts(&p).map(|p| p.to_string_lossy().into_owned()).map_err(|e| mlua::Error::runtime(format!("sandbox: {e}"))))?)?;
    g.set("__ws_sandbox", !sandbox_off())?;
    let n = lua.create_table()?;
    for (k, v) in [("health", GET_ENTITY_HEALTH), ("max_health", GET_PED_MAX_HEALTH), ("speed", GET_ENTITY_SPEED), ("vehicle", GET_VEHICLE_PED_IS_USING), ("wp_on", IS_WAYPOINT_ACTIVE), ("wp", GET_WAYPOINT_COORDS)] {
        n.set(k, v as i64)?;
    }
    g.set("__ws_natives", n)?;
    g.set("__ws_scripts", scripts_dir().map(|d| d.to_string_lossy().into_owned()))?;
    lua.load(PRELUDE).set_name("=altify").exec()
}

/// Lua side of the API, the limits and the sandbox. Runs once per state, before any script.
const PRELUDE: &str = r#"
local killed, path, sandbox, scripts = __ws_killed, __ws_path, __ws_sandbox, __ws_scripts
local queue_line, player_mem, nearby_raw = __ws_line, __ws_player, __ws_nearby
__ws_killed, __ws_path, __ws_sandbox, __ws_scripts = nil, nil, nil, nil
__ws_line, __ws_player, __ws_nearby = nil, nil, nil
local _error, _select, _type, _tostring, _concat, _log = error, select, type, tostring, table.concat, log
local _yield, _yieldable, _native, _asfloat, _now = coroutine.yield, coroutine.isyieldable, native, asfloat, now
local _on_tick, _cancel, _player, _ped_coords, _unv3 = on_tick, cancel, player, ped_coords, unv3
local _setmetatable0, _sqrt, _format, _tonumber = setmetatable, math.sqrt, string.format, tonumber

function wait(ms)
    if not _yieldable() then
        _error("wait: only in the script's own code, not in on_tick, every, after, on_key or on_stop handlers (use after(ms, fn))", 2)
    end
    return _yield("wait", _tonumber(ms) or 0)
end
sleep = wait

-- a chat or devcmd line: waits for the reply in the script's own code; in a handler (or with a
-- callback) it is queued, and the reply goes to the callback on a later frame
local function line(kind, text, cb)
    text = _tostring(text)
    if cb ~= nil and _type(cb) ~= "function" then _error("chat: the second argument must be a function", 3) end
    if cb == nil and _yieldable() then return _yield("line", kind, text) end
    queue_line(kind, text, cb)
    return nil
end
function devcmd(text, cb) return line(1, text, cb) end
function chat(text, cb) return line(0, (string.gsub(_tostring(text), "^%s*/", "")), cb) end

-- vec3: a point or a direction with x, y, z (native() takes one as a vector)
local V = {}
V.__index = V
function vec3(x, y, z)
    if _type(x) == "table" then x, y, z = x.x or x[1], x.y or x[2], x.z or x[3] end
    return _setmetatable0({x = _tonumber(x) or 0, y = _tonumber(y) or 0, z = _tonumber(z) or 0}, V)
end
function V.__add(a, b) return vec3(a.x + b.x, a.y + b.y, a.z + b.z) end
function V.__sub(a, b) return vec3(a.x - b.x, a.y - b.y, a.z - b.z) end
function V.__mul(a, b)
    if _type(a) == "number" then a, b = b, a end
    return vec3(a.x * b, a.y * b, a.z * b)
end
function V.__unm(a) return vec3(-a.x, -a.y, -a.z) end
function V.__eq(a, b) return a.x == b.x and a.y == b.y and a.z == b.z end
function V.__tostring(a) return _format("(%.2f, %.2f, %.2f)", a.x, a.y, a.z) end
function V.len(a) return _sqrt(a.x * a.x + a.y * a.y + a.z * a.z) end
function V.dist(a, b) return (a - b):len() end
function V.dist2d(a, b) local dx, dy = a.x - b.x, a.y - b.y return _sqrt(dx * dx + dy * dy) end
function V.unpack(a) return a.x, a.y, a.z end

function teleport(x, y, z)
    if _type(x) == "table" then x, y, z = x.x, x.y, x.z end
    x, y, z = _tonumber(x), _tonumber(y), _tonumber(z)
    if not (x and y and z) then _error("teleport: needs x, y, z or a vec3", 2) end
    return devcmd(_format("tp %.3f %.3f %.3f", x, y, z))
end

-- the player: player() is still the ped handle, the rest are fields
local natives = __ws_natives
__ws_natives = nil
player = _setmetatable0({}, {__call = function(_, ...) return _player(...) end})
function player.ped() return _player() end
function player.pos()
    local x, y, z = player_mem()
    if x then return vec3(x, y, z) end
    x, y, z = _ped_coords()
    if x then return vec3(x, y, z) end
    return nil
end
function player.vehicle()
    local p = _player()
    if not p then return nil end
    local a, b = _native(natives.vehicle, p, 0)
    if a and a ~= 0 then return {a, b} end
    return nil
end
function player.in_vehicle() return player.vehicle() ~= nil end
function player.health()
    local p = _player()
    if not p then return nil end
    local hp, max = _native(natives.health, p), _native(natives.max_health, p)
    return hp and (hp & 0xffffffff), max and (max & 0xffffffff)
end
function player.speed()
    local e = player.vehicle() or _player()
    if not e then return nil end
    local r = _native(natives.speed, e)
    return r and _asfloat(r) or nil
end
function waypoint()
    local on = _native(natives.wp_on)
    if not on or (on & 0xff) == 0 then return nil end
    local a, b = _native(natives.wp)
    if not a then return nil end
    return vec3(_unv3(a, b))
end

-- nearby: lists of {handle, model, pos, dist}, nearest first (plugin API 1.1)
nearby = {}
local function near(kind, r, max, at)
    at = at or player.pos()
    if not at then return {} end
    local list = nearby_raw(kind, at.x, at.y, at.z, _tonumber(r) or 100, _tonumber(max) or 64)
    for i = 1, #list do
        local e = list[i]
        e.pos, e.x, e.y, e.z = vec3(e.x, e.y, e.z), nil, nil, nil
    end
    return list
end
function nearby.peds(r, max, at) return near(0, r, max, at) end
function nearby.vehicles(r, max, at) return near(1, r, max, at) end

-- timers: ticks that watch the clock (cancel(id) ends one)
function after(ms, fn)
    if _type(fn) ~= "function" then _error("after: after(ms, fn)", 2) end
    local due = _now() + (_tonumber(ms) or 0)
    local id
    id = _on_tick(function()
        if _now() >= due then
            _cancel(id)
            fn()
        end
    end)
    return id
end
function every(ms, fn)
    if _type(fn) ~= "function" then _error("every: every(ms, fn)", 2) end
    ms = _tonumber(ms) or 0
    if ms < 0 then ms = 0 end
    local due = _now() + ms
    return _on_tick(function()
        local t = _now()
        if t >= due then
            due = t + ms
            fn()
        end
    end)
end

-- a script ended by the limits stays ended: these pass the error on instead of catching it
local function after(...)
    local m = killed()
    if m then _error(m, 0) end
    return ...
end
local _pcall, _xpcall, _resume, _wrap = pcall, xpcall, coroutine.resume, coroutine.wrap
pcall = function(...) return after(_pcall(...)) end
xpcall = function(...) return after(_xpcall(...)) end
coroutine.resume = function(...) return after(_resume(...)) end
coroutine.wrap = function(f)
    local g = _wrap(f)
    return function(...) return after(g(...)) end
end

-- Lua runs finalizers with hooks off, so a __gc that never returns could not be ended: none
local _setmetatable, _rawget = setmetatable, rawget
setmetatable = function(t, mt)
    if _type(mt) == "table" and _rawget(mt, "__gc") ~= nil then
        _error("setmetatable: __gc finalizers are not allowed here (they run outside the time limit)", 2)
    end
    return _setmetatable(t, mt)
end

-- output to the console's output pane (the game has no console of its own)
print = function(...) return _log(...) end
io.write = function(...)
    local t = {}
    for i = 1, _select('#', ...) do t[#t + 1] = _tostring((_select(i, ...))) end
    _log(_concat(t))
    return io
end

-- source text only: precompiled chunks can crash the VM
local _load, _loadfile = load, loadfile
load = function(chunk, name, mode, ...)
    if _select('#', ...) > 0 then return _load(chunk, name, "t", ...) end
    return _load(chunk, name, "t")
end
os.exit = nil

if sandbox then
    local _open, _lines, _input, _output = io.open, io.lines, io.input, io.output
    local _remove, _rename = os.remove, os.rename
    local function need(p, what)
        if p == nil then _error(what .. " needs a file name in the scripts folder", 3) end
        return path(p)
    end
    io.open = function(p, m) return _open(need(p, "io.open"), m) end
    io.lines = function(p, ...) return _lines(need(p, "io.lines"), ...) end
    io.input = function(f) if _type(f) == "string" then return _input(path(f)) end return _input(f) end
    io.output = function(f) if _type(f) == "string" then return _output(path(f)) end return _output(f) end
    io.popen, io.tmpfile = nil, nil
    io.read = function() _error("io.read: the game has no console input", 2) end
    os.execute, os.getenv, os.tmpname, os.setlocale = nil, nil, nil, nil
    os.remove = function(p) return _remove(need(p, "os.remove")) end
    os.rename = function(a, b) return _rename(need(a, "os.rename"), need(b, "os.rename")) end
    loadfile = function(p, mode, ...)
        local full = need(p, "loadfile")
        if _select('#', ...) > 0 then return _loadfile(full, "t", ...) end
        return _loadfile(full, "t")
    end
    dofile = function(p)
        local f, e = _loadfile(need(p, "dofile"), "t")
        if not f then _error(e, 2) end
        return f()
    end
    package.loadlib = nil
    package.cpath = ""
    if scripts then package.path = scripts .. "\\?.lua;" .. scripts .. "\\?\\init.lua" end
    local preload = package.searchers[1]
    package.searchers = {
        preload,
        function(name)
            local ok, p = _pcall(path, (string.gsub(name, "%.", "/")) .. ".lua")
            if not ok then return "\n\t" .. _tostring(p) end
            local f, e = _loadfile(p, "t")
            if not f then return "\n\t" .. _tostring(e) end
            return f, p
        end,
    }
else
    loadfile = function(p, mode, ...)
        if _select('#', ...) > 0 then return _loadfile(p, "t", ...) end
        return _loadfile(p, "t")
    end
end
"#;

fn new_lua() -> mlua::Result<Lua> {
    let lua = Lua::new();
    lua.set_memory_limit(MEMORY_LIMIT)?;
    lua.set_global_hook(HookTriggers::new().every_nth_instruction(HOOK_EVERY), |_, _| {
        if !ARMED.load(Ordering::Relaxed) {
            return Ok(VmState::Continue);
        }
        let why = KILLED.load(Ordering::Relaxed);
        if why != 0 {
            return Err(mlua::Error::runtime(kill_message(why)));
        }
        let used = USED.fetch_add(u64::from(HOOK_EVERY), Ordering::Relaxed) + u64::from(HOOK_EVERY);
        let why = if used > BUDGET {
            1
        } else if now_ns().saturating_sub(STARTED.load(Ordering::Relaxed)) > TIME_LIMIT.as_nanos() as u64 {
            2
        } else {
            return Ok(VmState::Continue);
        };
        KILLED.store(why, Ordering::Relaxed);
        Err(mlua::Error::runtime(kill_message(why)))
    })?;
    install_api(&lua)?;
    Ok(lua)
}

// ---------------------------------------------------------------------------------------------
// script thread

/// Per frame on the game script thread (the plugin's on_tick, under its panic guard).
pub fn frame() {
    let mut rt = match RT.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return,
        Err(TryLockError::Poisoned(p)) => {
            // a panic went through Lua last time: that state is not trusted any more
            let mut g = p.into_inner();
            if let Some(old) = g.take() {
                drop_state(old);
                say("lua: the Lua state broke (a panic inside a call): every script ended, the next run starts fresh");
            }
            RT.clear_poison();
            g
        }
    };
    // taken only once the state is ours, so a busy frame loses nothing
    let reqs = std::mem::take(&mut *lock(&INBOX));
    if reqs.is_empty() && rt.as_ref().is_none_or(|r| r.scripts.is_empty()) {
        lock(&KEYQ).clear();
        return;
    }
    for r in reqs {
        match r {
            Req::Stop(None) => {
                if let Some(mut old) = rt.take() {
                    let scripts = std::mem::take(&mut old.scripts);
                    let n = scripts.len();
                    for mut s in scripts {
                        finish(&old.lua, &mut s);
                    }
                    drop_state(old);
                    log!("lua: stopped {n} script(s), the Lua state is fresh at the next run");
                }
            }
            Req::Stop(Some(name)) => {
                if let Some(rt) = rt.as_mut() {
                    let n = end_named(rt, &name);
                    if n > 0 {
                        log!("lua: stopped {n} script(s)");
                    }
                }
            }
            Req::Run { name, code, first } => {
                if rt.is_none() {
                    match new_lua() {
                        Ok(lua) => *rt = Some(Rt { lua, scripts: Vec::new() }),
                        Err(e) => {
                            let m = format!("lua: could not start: {e}");
                            say(&m);
                            if let Some(tx) = first {
                                let _ = tx.send(m);
                            }
                            continue;
                        }
                    }
                }
                let Some(r) = rt.as_mut() else { continue };
                end_named(r, &name);
                start(r, name, &code, first);
            }
        }
    }
    let Some(r) = rt.as_mut() else {
        lock(&RUNNING).clear();
        lock(&KEYQ).clear();
        return;
    };
    let started = Instant::now();
    let now = clock();
    let mut replies = std::mem::take(&mut *lock(&REPLIES));
    // key downs, unless the menu, the chat, another overlay or the console has the keyboard
    let mut keys = std::mem::take(&mut *lock(&KEYQ));
    let busy = api::UI_MENU_OPEN | api::UI_CHAT_TYPING | api::UI_OTHER_OVERLAY;
    if crate::console::is_open() || host().is_some_and(|h| h.ui_state() & busy != 0) {
        keys.clear();
    }
    // a different script first each frame, so one that is always slow does not starve the rest
    if r.scripts.len() > 1 {
        r.scripts.rotate_left(1);
    }
    let mut i = 0;
    while i < r.scripts.len() {
        if started.elapsed() > FRAME_LIMIT {
            break;
        }
        let s = &mut r.scripts[i];
        sweep(&r.lua, s);
        // the body: a reply it waits for, or its wait is over
        let due = s.co.status() == ThreadStatus::Resumable
            && match s.awaiting {
                Some(req) => replies.iter().any(|x| x.0 == s.id && x.1 == req),
                None => s.wake <= now,
            };
        if due {
            let reply = s.awaiting.and_then(|req| replies.iter().position(|x| x.0 == s.id && x.1 == req)).map(|at| replies.swap_remove(at).2);
            let arg = reply.map_or(Value::Nil, |t| r.lua.create_string(&t).map_or(Value::Nil, Value::String));
            step(&r.lua, s, arg);
        }
        // callbacks of queued lines
        let mut k = 0;
        while k < replies.len() && !s.stopped {
            let (sid, req) = (replies[k].0, replies[k].1);
            if sid == s.id && s.handlers.iter().any(|h| h.id == req && h.kind == Kind::Reply) {
                let text = replies.swap_remove(k).2;
                let arg = r.lua.create_string(&text).map_or(Value::Nil, Value::String);
                call_handler(&r.lua, s, req, arg, true);
            } else {
                k += 1;
            }
        }
        for &vk in &keys {
            let ids: Vec<u64> = s.handlers.iter().filter(|h| h.kind == Kind::Key(vk)).map(|h| h.id).collect();
            for id in ids {
                if s.stopped {
                    break;
                }
                call_handler(&r.lua, s, id, Value::Nil, false);
            }
        }
        let ticks: Vec<u64> = s.handlers.iter().filter(|h| h.kind == Kind::Tick).map(|h| h.id).collect();
        for id in ticks {
            if s.stopped {
                break;
            }
            call_handler(&r.lua, s, id, Value::Nil, false);
        }
        if s.alive() {
            i += 1;
        } else {
            let mut s = r.scripts.remove(i);
            finish(&r.lua, &mut s);
        }
    }
    // replies for scripts still there wait for the next frame; the rest are dropped
    replies.retain(|x| r.scripts.iter().any(|s| s.id == x.0));
    lock(&REPLIES).extend(replies);
    // cancelled ids no script holds any more are forgotten
    lock(&CANCELLED).retain(|id| r.scripts.iter().any(|s| s.handlers.iter().any(|h| h.id == *id)));
    // finalizers run here: under the limits like any script code
    arm();
    let _ = r.lua.gc_step();
    disarm();
    *lock(&RUNNING) = r.scripts.iter().map(|s| s.name.clone()).collect();
}

/// Ends every script called `name` (its on_stop handlers run): how many.
fn end_named(r: &mut Rt, name: &str) -> usize {
    let (gone, keep): (Vec<Script>, Vec<Script>) = std::mem::take(&mut r.scripts).into_iter().partition(|s| s.name == name);
    r.scripts = keep;
    let n = gone.len();
    for mut s in gone {
        finish(&r.lua, &mut s);
    }
    n
}

/// Takes the handlers `cancel` named out of `s`.
fn sweep(lua: &Lua, s: &mut Script) {
    let mut c = lock(&CANCELLED);
    if c.is_empty() {
        return;
    }
    let mut k = 0;
    while k < s.handlers.len() {
        if let Some(at) = c.iter().position(|id| *id == s.handlers[k].id) {
            c.swap_remove(at);
            let h = s.handlers.swap_remove(k);
            let _ = lua.remove_registry_value(h.f);
        } else {
            k += 1;
        }
    }
}

/// Calls one handler of `s` (unless it was cancelled meanwhile). `once`: it goes after the call.
fn call_handler(lua: &Lua, s: &mut Script, id: u64, arg: Value, once: bool) {
    sweep(lua, s);
    let Some(at) = s.handlers.iter().position(|h| h.id == id) else { return };
    let f: Option<Function> = lua.registry_value(&s.handlers[at].f).ok();
    if once {
        let h = s.handlers.swap_remove(at);
        let _ = lua.remove_registry_value(h.f);
    }
    if let Some(f) = f {
        as_script(lua, s, || f.call::<()>(arg));
    }
}

/// A script ends (its body and handlers are done, it was stopped, it failed, or it was run again
/// under the same name): its on_stop handlers run once, then its handlers are let go.
fn finish(lua: &Lua, s: &mut Script) {
    s.stopped = true;
    let stops: Vec<u64> = s.handlers.iter().filter(|h| h.kind == Kind::Stop).map(|h| h.id).collect();
    for id in stops {
        call_handler(lua, s, id, Value::Nil, true);
    }
    for h in s.handlers.drain(..) {
        let _ = lua.remove_registry_value(h.f);
    }
}

fn start(r: &mut Rt, name: String, code: &str, first: Option<mpsc::Sender<String>>) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let chunk = r.lua.load(format!("return {code}")).set_name(format!("={name}")).into_function().or_else(|_| r.lua.load(code).set_name(format!("={name}")).into_function());
    let co = match chunk.and_then(|f| r.lua.create_thread(f)) {
        Ok(co) => co,
        Err(e) => {
            let m = format!("{name}: {}", short(&e));
            say(&m);
            if let Some(tx) = first {
                let _ = tx.send(m);
            }
            return;
        }
    };
    log!("lua: {name} started (#{id})");
    let mut s = Script { id, name, co, wake: clock(), awaiting: None, handlers: Vec::new(), stopped: false, first };
    step(&r.lua, &mut s, Value::Nil);
    if s.alive() {
        r.scripts.push(s);
    } else {
        finish(&r.lua, &mut s);
    }
}

/// Runs `f` as script `s` under a fresh instruction budget and time limit, then takes any
/// handler it made. A script the limits ended is ended whatever `f` returned.
fn as_script<R>(lua: &Lua, s: &mut Script, f: impl FnOnce() -> mlua::Result<R>) -> Option<R> {
    let outer = CURRENT.swap(s.id, Ordering::Relaxed);
    let _ = lua.unset_named_registry_value("ws_stop");
    arm();
    let out = f();
    let killed = disarm();
    CURRENT.store(outer, Ordering::Relaxed);
    let made = std::mem::take(&mut *lock(&NEW));
    if s.stopped {
        // a handler that runs while its script ends (on_stop) adds nothing
        for h in made {
            let _ = lua.remove_registry_value(h.f);
        }
    } else {
        s.handlers.extend(made);
        sweep(lua, s);
    }
    let stop_called = lua.named_registry_value::<Option<bool>>("ws_stop").ok().flatten().unwrap_or(false);
    match out {
        _ if killed != 0 => {
            s.stopped = true;
            let m = format!("{} {}", s.name, kill_message(killed));
            say(&m);
            report_first(s, m);
            None
        }
        Ok(v) => Some(v),
        Err(_) if stop_called => {
            s.stopped = true;
            log!("lua: {} stopped itself", s.name);
            report_first(s, format!("{}: stopped", s.name));
            None
        }
        Err(e) => {
            s.stopped = true;
            let m = format!("{} error: {}", s.name, short(&e));
            say(&m);
            report_first(s, m);
            None
        }
    }
}

fn report_first(s: &mut Script, m: String) {
    if let Some(tx) = s.first.take() {
        let _ = tx.send(m);
    }
}

fn step(lua: &Lua, s: &mut Script, arg: Value) {
    s.awaiting = None;
    let co = s.co.clone();
    let Some(out) = as_script(lua, s, || co.resume::<MultiValue>(arg)) else { return };
    if co.status() == ThreadStatus::Resumable {
        // a yield: ("wait", ms) or ("line", kind, text)
        let v: Vec<Value> = out.into_iter().collect();
        let word = v.first().and_then(|k| k.as_string().and_then(|k| k.to_str().ok().map(|k| k.to_string())));
        match (word.as_deref(), v.get(1), v.get(2)) {
            (Some("line"), Some(kind), Some(Value::String(t))) => {
                let req = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                s.awaiting = Some(req);
                let kind = if kind.as_i64() == Some(1) { api::LINE_DEVCMD } else { api::LINE_CHAT };
                lock(&OUTBOX).push(Line { script: s.id, req, kind, text: t.to_string_lossy() });
            }
            (Some("wait"), w, _) => {
                let ms = w.and_then(|w| w.as_f64().or_else(|| w.as_i64().map(|i| i as f64))).filter(|m| !m.is_nan()).unwrap_or(0.0).clamp(0.0, 86_400_000.0);
                s.wake = clock() + Duration::from_millis(ms as u64);
            }
            _ => s.wake = clock(),
        }
        let m = format!("{} running (#{})", s.name, s.id);
        report_first(s, m);
    } else {
        let shown: Vec<String> = out.iter().map(|v| show(v, 0)).collect();
        let m = if shown.is_empty() { format!("{}: ok", s.name) } else { shown.join("  ") };
        if s.first.is_none() && !shown.is_empty() {
            say(&format!("{}: {m}", s.name));
        }
        report_first(s, m);
    }
}

/// A result for the output: tables one level deep and at most 50 items (a table may hold itself).
fn show(v: &Value, depth: usize) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::String(s) => s.to_string_lossy(),
        // a table with __tostring (vec3) shows as tostring does, at any depth
        Value::Table(t) if t.metatable().is_some_and(|m| m.contains_key("__tostring").unwrap_or(false)) => {
            v.to_string().unwrap_or_else(|_| "{...}".into())
        }
        Value::Table(_) if depth > 0 => "{...}".into(),
        Value::Table(t) => {
            let mut items: Vec<String> = t.sequence_values::<Value>().flatten().take(51).map(|x| show(&x, depth + 1)).collect();
            if items.is_empty() {
                // no list part: the named fields, in key order so the output is stable
                let mut named: Vec<(String, String)> = t.pairs::<Value, Value>().flatten().take(51).map(|(k, x)| (show(&k, depth + 1), show(&x, depth + 1))).collect();
                named.sort();
                items = named.into_iter().map(|(k, x)| format!("{k} = {x}")).collect();
            }
            if items.len() > 50 {
                items.truncate(50);
                items.push("...".into());
            }
            format!("{{{}}}", items.join(", "))
        }
        other => other.to_string().unwrap_or_else(|_| format!("<{}>", other.type_name())),
    }
}

fn short(e: &mlua::Error) -> String {
    let t = e.to_string();
    t.lines().next().unwrap_or(&t).replace("runtime error: ", "")
}

// ---------------------------------------------------------------------------------------------
// worker thread

fn submit(name: String, code: String, first: Option<mpsc::Sender<String>>) {
    lock(&INBOX).push(Req::Run { name, code, first });
}

/// chat `/lua <code>` and devcmd `lua <code>`: runs it, the first result (or "running").
pub fn run_code(code: &str) -> String {
    if code.trim().is_empty() {
        return "usage: lua <code>".into();
    }
    if !ready() {
        return "lua: the game script thread is not hooked yet".into();
    }
    let (tx, rx) = mpsc::channel();
    let id = NEXT_ID.load(Ordering::Relaxed);
    submit(format!("lua{id}"), code.to_string(), Some(tx));
    rx.recv_timeout(ONE_LINER_WAIT).unwrap_or_else(|_| "lua: queued (no script frame yet)".into())
}

fn file_for(name: &str) -> Option<PathBuf> {
    script_path(name)
}

fn hot(code: &str) -> bool {
    code.lines().take(5).any(|l| l.trim_start().starts_with("--") && l.contains(HOT_FLAG))
}

fn read_script(path: &Path) -> Result<String, String> {
    match api::read_capped(path, MAX_SCRIPT_FILE) {
        Ok(Some(t)) => Ok(t),
        Ok(None) => Err(format!("lua: no {}", path.display())),
        Err(e) => Err(format!("lua: cannot read {e}")),
    }
}

fn run_path(path: &Path, name: String, first: Option<mpsc::Sender<String>>) -> Result<(), String> {
    let code = read_script(path)?;
    if hot(&code) {
        let mut w = lock(&WATCH);
        let when = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        w.retain(|x| x.0 != path);
        w.push((path.to_path_buf(), name.clone(), when));
    }
    submit(name, code, first);
    Ok(())
}

/// chat `/luarun <file>`, devcmd `luarun <file>`: scripts\<file>.lua.
pub fn run_file(name: &str) -> String {
    let Some(path) = file_for(name) else { return "usage: luarun <file> (scripts\\<file>.lua, a name inside the scripts folder)".into() };
    if !path.exists() {
        return format!("lua: no {}", path.display());
    }
    if !ready() {
        return "lua: the game script thread is not hooked yet".into();
    }
    let (tx, rx) = mpsc::channel();
    let stem = name.trim().trim_end_matches(".lua").replace('\\', "/");
    match run_path(&path, stem, Some(tx)) {
        Ok(()) => rx.recv_timeout(ONE_LINER_WAIT).unwrap_or_else(|_| "lua: queued".into()),
        Err(e) => e,
    }
}

/// The Lua console (console.rs): runs `code` as script `name` without waiting; the first
/// result (a value, "running", an error) arrives on the receiver.
pub fn start_code(name: &str, code: &str) -> Result<mpsc::Receiver<String>, String> {
    if !ready() {
        return Err("lua: the game script thread is not hooked yet".into());
    }
    let (tx, rx) = mpsc::channel();
    submit(name.to_string(), code.to_string(), Some(tx));
    Ok(rx)
}

/// The Lua console: scripts\<rel>.lua ("autorun/x" too) as script `rel`, without waiting.
pub fn start_file(rel: &str) -> Result<mpsc::Receiver<String>, String> {
    let Some(path) = file_for(rel) else { return Err(format!("lua: bad script name {rel}")) };
    if !ready() {
        return Err("lua: the game script thread is not hooked yet".into());
    }
    let (tx, rx) = mpsc::channel();
    run_path(&path, rel.trim_end_matches(".lua").to_string(), Some(tx))?;
    Ok(rx)
}

/// chat `/luastop`: every script ends (hot-reload watches too), and the Lua state goes: the next
/// run starts a fresh one (and reads the sandbox setting again).
pub fn stop_all() -> String {
    lock(&WATCH).clear();
    lock(&INBOX).push(Req::Stop(None));
    lock(&OUTBOX).clear();
    "lua: all scripts stopped".into()
}

/// The worker runs the chat and devcmd lines scripts queued; the replies go back to them.
fn run_lines(run: impl Fn(u32, &str) -> String) {
    let lines = std::mem::take(&mut *lock(&OUTBOX));
    for l in lines {
        let out = run(l.kind, &l.text);
        let what = if l.kind == api::LINE_DEVCMD { "devcmd" } else { "chat" };
        log!("lua {what}: {} -> {}", l.text, out.replace('\n', " | "));
        lock(&REPLIES).push((l.script, l.req, out));
    }
}

/// Worker tick (the plugin's thread): autorun once, chat and devcmd lines scripts queued, hot reload.
pub fn tick() {
    let Some(h) = host() else { return };
    if !AUTORUN_DONE.swap(true, Ordering::Relaxed) {
        autorun();
    }
    run_lines(|kind, line| crate::guard("lua line", || h.run_line(kind, line)));
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = lock(&LAST);
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let changed: Vec<(PathBuf, String)> = lock(&WATCH)
        .iter_mut()
        .filter_map(|(p, n, when)| {
            let now = std::fs::metadata(&*p).and_then(|m| m.modified()).ok();
            (now.is_some() && now != *when).then(|| {
                *when = now;
                (p.clone(), n.clone())
            })
        })
        .collect();
    for (p, n) in changed {
        say(&format!("lua: {n} changed, re-running"));
        if let Err(e) = run_path(&p, n, None) {
            say(&e);
        }
    }
}

fn autorun() {
    let Some(dir) = scripts_dir().map(|d| d.join("autorun")) else { return };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lua"))).collect();
    files.sort();
    for p in files {
        let name = format!("autorun/{}", p.file_stem().unwrap_or_default().to_string_lossy());
        log!("lua: autorun {}", p.display());
        if let Err(e) = run_path(&p, name, None) {
            say(&e);
        }
    }
}

/// Plugin unload, after the host stopped calling the tick (no frame can be running): drop
/// every script and the state.
pub fn shutdown() {
    lock(&INBOX).clear();
    lock(&OUTBOX).clear();
    lock(&REPLIES).clear();
    lock(&WATCH).clear();
    lock(&RUNNING).clear();
    for w in WATCHED.iter().chain(HELD.iter()) {
        w.store(0, Ordering::Relaxed);
    }
    lock(&KEYQ).clear();
    // no on_stop handlers here: the game may be going away
    let old = lock(&RT).take();
    let n = old.map_or(0, drop_state);
    AUTORUN_DONE.store(false, Ordering::Relaxed);
    if n > 0 {
        log!("lua: unloaded {n} script(s)");
    }
}

/// The running scripts as of the last frame (never waits on a frame that runs Lua).
pub fn running() -> Vec<String> {
    lock(&RUNNING).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn run_now(code: &str) -> String {
        let (tx, rx) = mpsc::channel();
        submit("t".into(), code.into(), Some(tx));
        frame();
        rx.try_recv().unwrap_or_default()
    }

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let g = lock(&SERIAL);
        shutdown();
        g
    }

    #[test]
    fn expressions_return_their_value() {
        let _s = fresh();
        assert_eq!(run_now("1 + 2"), "3");
        assert_eq!(run_now("joaat('adder')"), format!("{}", api::joaat("adder")));
        assert_eq!(run_now("local x = 5"), "t: ok");
        shutdown();
    }

    #[test]
    fn endless_loop_hits_the_budget() {
        let _s = fresh();
        let out = run_now("while true do end");
        assert!(out.contains("ended"), "{out}");
        // the state still works after
        assert_eq!(run_now("2 * 2"), "4");
        shutdown();
    }

    #[test]
    fn the_limits_cannot_be_caught() {
        let _s = fresh();
        for code in [
            "while true do pcall(function() while true do end end) end",
            "while true do xpcall(function() while true do end end, function(e) return e end) end",
            "while true do coroutine.resume(coroutine.create(function() while true do end end)) end",
            "local f = coroutine.wrap(function() while true do end end) while true do pcall(f) end",
            "while true do pcall(table.sort, {3, 2, 1, 5, 4}, function(a, b) while true do end end) end",
            "while true do pcall(string.gsub, 'aaaa', 'a', function() while true do end end) end",
            "local t = setmetatable({}, {__index = function() while true do end end}) while true do pcall(function() return t.x end) end",
        ] {
            let t0 = Instant::now();
            let out = run_now(code);
            assert!(out.contains("ended"), "{code}: {out}");
            assert!(t0.elapsed() < Duration::from_secs(3), "{code}: took {:?}", t0.elapsed());
            assert!(running().is_empty(), "{code}");
        }
        assert_eq!(run_now("2 * 3"), "6");
        shutdown();
    }

    #[test]
    fn slow_c_calls_hit_the_time_limit() {
        let _s = fresh();
        // few instructions, each slow: the instruction budget alone would let this run for long
        let t0 = Instant::now();
        let out = run_now("local s = string.rep('a', 2000000) while true do local _ = s:upper() end");
        assert!(out.contains("ended") && out.contains("ms"), "{out}");
        assert!(t0.elapsed() < Duration::from_millis(600), "took {:?}", t0.elapsed());
        shutdown();
    }

    #[test]
    fn memory_is_limited() {
        let _s = fresh();
        let out = run_now("local t = {} for i = 1, 100 do t[i] = string.rep('x', 64 * 1024 * 1024) .. i end return #t");
        assert!(out.contains("error"), "{out}");
        assert_eq!(run_now("1"), "1", "the state still works");
        shutdown();
    }

    #[test]
    fn finalizers_are_refused() {
        let _s = fresh();
        // Lua runs __gc with hooks off: an endless one would hang the game, so none are made
        let out = run_now("setmetatable({}, {__gc = function() while true do end end})");
        assert!(out.contains("__gc"), "{out}");
        assert_eq!(run_now("return getmetatable(setmetatable({}, {__index = {a = 1}})).__index.a"), "1");
        // a stopped run leaves nothing that limits the next state's prelude
        run_now("while true do end");
        stop_all();
        frame();
        assert_eq!(run_now("1 + 1"), "2");
        shutdown();
    }

    #[test]
    fn errors_do_not_panic_and_wait_yields() {
        let _s = fresh();
        assert!(run_now("error('boom')").contains("boom"));
        assert!(run_now("wait(10) return 1").contains("running"));
        assert_eq!(running(), vec!["t".to_string()]);
        std::thread::sleep(Duration::from_millis(20));
        frame();
        assert!(running().is_empty());
        assert!(run_now("wait(0/0) return 2").contains("running"), "NaN waits are no wait");
        frame();
        assert!(run_now("syntax error here").contains("error") || run_now("syntax error here").contains("expected"));
        shutdown();
    }

    #[test]
    fn errors_reach_the_output_pane() {
        let _s = fresh();
        crate::console::take_out();
        run_now("error('visible')");
        run_now("on_tick(function() error('in a tick') end)");
        frame();
        run_now("print('hello', 1, nil) io.write('a', 2)");
        let out = crate::console::take_out().join("\n");
        assert!(out.contains("visible"), "{out}");
        assert!(out.contains("in a tick"), "{out}");
        assert!(out.contains("hello 1 nil") && out.contains("a2"), "{out}");
        shutdown();
    }

    #[test]
    fn on_tick_runs_until_stop() {
        let _s = fresh();
        run_now("n = 0 on_tick(function() n = n + 1 if n >= 3 then stop() end end)");
        for _ in 0..5 {
            frame();
        }
        assert!(running().is_empty());
        assert_eq!(run_now("n"), "3");
        shutdown();
    }

    #[test]
    fn an_endless_tick_ends_its_script() {
        let _s = fresh();
        run_now("on_tick(function() while true do end end)");
        let t0 = Instant::now();
        frame();
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert!(running().is_empty());
        shutdown();
    }

    #[test]
    fn luastop_drops_the_state() {
        let _s = fresh();
        run_now("x = 7 on_tick(function() end)");
        assert_eq!(running().len(), 1);
        stop_all();
        frame();
        assert!(running().is_empty());
        assert_eq!(run_now("x"), "nil", "a fresh state");
        shutdown();
    }

    #[test]
    fn devcmd_yields_to_the_worker() {
        let _s = fresh();
        assert!(run_now("return devcmd('racers 1')").contains("running"));
        let l = lock(&OUTBOX).pop().unwrap();
        assert_eq!((l.kind, l.text.as_str()), (api::LINE_DEVCMD, "racers 1"));
        lock(&REPLIES).push((l.script, l.req, "ok racers".into()));
        frame();
        assert!(running().is_empty());
        shutdown();
    }

    // ---- the helpers, against the fake host -------------------------------------------------

    /// Runs `code` as script "t" against a fresh fake host; the first result.
    fn with_fake(code: &str) -> String {
        fake::install();
        run_now(code)
    }

    fn out_text() -> String {
        crate::console::take_out().join("\n")
    }

    #[test]
    fn player_helpers_call_the_right_natives() {
        let _s = fresh();
        fake::install();
        fake::with(|f| {
            f.pos = [10.0, 20.0, 30.0];
            f.health = 150;
            f.max_health = 200;
            f.speed = 12.5;
        });
        assert_eq!(run_now("return player.ped()"), "{7, 8}");
        assert_eq!(run_now("return player()"), "{7, 8}", "player() is still the handle");
        assert_eq!(run_now("local p = player.pos() return p.x, p.y, p.z"), "10  20  30");
        assert_eq!(run_now("return tostring(player.pos())"), "(10.00, 20.00, 30.00)");
        assert_eq!(run_now("return player.vehicle() == nil, player.in_vehicle()"), "true  false");
        assert_eq!(run_now("return player.health()"), "150  200");
        assert_eq!(run_now("return player.speed()"), "12.5");
        fake::with(|f| f.vehicle = Some([3, 4]));
        assert_eq!(run_now("return player.vehicle()"), "{3, 4}");
        assert_eq!(run_now("return player.in_vehicle()"), "true");
        let calls = fake::with(|f| std::mem::take(&mut f.calls));
        assert!(calls.contains(&(GET_ENTITY_HEALTH, vec![7, 8])), "{calls:?}");
        assert!(calls.contains(&(GET_PED_MAX_HEALTH, vec![7, 8])));
        assert!(calls.contains(&(GET_VEHICLE_PED_IS_USING, vec![7, 8, 0])));
        run_now("return player.speed()");
        let calls = fake::with(|f| std::mem::take(&mut f.calls));
        assert!(calls.contains(&(GET_ENTITY_SPEED, vec![3, 4])), "the vehicle's speed when in one: {calls:?}");
        // no memory read: the position comes from the native
        fake::with(|f| f.mem = false);
        assert_eq!(run_now("local p = player.pos() return p.x"), "10");
        assert!(fake::with(|f| f.calls.iter().any(|c| c.0 == GET_ENTITY_COORDS)));
        fake::remove();
        assert_eq!(run_now("return player.pos() == nil, player.health() == nil"), "true  true", "no host: nil, no error");
        shutdown();
    }

    #[test]
    fn waypoint_and_nearby() {
        let _s = fresh();
        assert_eq!(with_fake("return waypoint() == nil"), "true");
        fake::with(|f| f.waypoint = Some([1.5, -2.0, 3.0]));
        assert_eq!(run_now("return tostring(waypoint())"), "(1.50, -2.00, 3.00)");
        fake::with(|f| {
            f.vehicles = vec![api::Nearby { handle: [5, 6], model: 99, pos: [1.0, 2.0, 3.0], dist: 4.5 }];
            f.peds = vec![api::Nearby::default(); 3];
        });
        assert_eq!(run_now("local v = nearby.vehicles(50) return #v, v[1].handle, v[1].model, v[1].dist, tostring(v[1].pos)"), "1  {5, 6}  99  4.5  (1.00, 2.00, 3.00)");
        assert_eq!(run_now("return #nearby.peds()"), "3");
        assert_eq!(run_now("return #nearby.peds(10, 2)"), "2", "max is kept");
        assert!(run_now("return nearby.vehicles(0)").contains("radius"));
        assert!(run_now("return nearby.vehicles(5000)").contains("radius"));
        fake::remove();
        shutdown();
    }

    #[test]
    fn chat_waits_in_the_body_and_queues_in_handlers() {
        let _s = fresh();
        fake::install();
        crate::console::take_out();
        assert!(run_now("reply = chat('/weather') log('got', reply)").contains("running"));
        fake::pump();
        frame();
        assert!(out_text().contains("got weather: Game, Sunny, Clear"));
        assert_eq!(fake::with(|f| f.lines.clone()), vec![(api::LINE_CHAT, "weather".to_string())], "the slash is dropped");
        // in a handler: queued, the reply goes to the callback
        run_now("on_key('F6', function() local r = chat('heal', function(t) log('cb', t) stop() end) log('returned', r) end)");
        key_event(0x75, true, false);
        frame();
        assert!(out_text().contains("returned nil"));
        fake::pump();
        frame();
        assert!(out_text().contains("cb ok: heal"));
        assert!(running().is_empty(), "stop() in the callback ended it");
        // devcmd goes as a dev line
        fake::with(|f| f.lines.clear());
        run_now("devcmd('mark x')");
        fake::pump();
        assert_eq!(fake::with(|f| f.lines.clone()), vec![(api::LINE_DEVCMD, "mark x".to_string())]);
        frame();
        assert!(run_now("chat('x', 5)").contains("function"));
        fake::remove();
        shutdown();
    }

    #[test]
    fn timers_follow_the_clock() {
        let _s = fresh();
        fake::install();
        crate::console::take_out();
        run_now("n = 0 t = every(100, function() n = n + 1 end) after(250, function() log('after fired') end)");
        assert_eq!(running(), vec!["t".to_string()]);
        for _ in 0..5 {
            fake::advance(60);
            frame();
        }
        assert!(out_text().contains("after fired"));
        assert_eq!(run_now("return n"), "2", "every 100 ms over 300 ms, checked each 60 ms frame");
        // a one-liner replaces script t: cancel from a new script stops the old timer's script
        run_now("x = 0 id = every(0, function() x = x + 1 end)");
        frame();
        frame();
        assert_eq!(run_now("cancel(id) return x"), "3", "a new run of t ended the old t: its every stopped");
        run_now("y = 0 id2 = every(0, function() y = y + 1 if y == 2 then cancel(id2) end end)");
        for _ in 0..5 {
            frame();
        }
        assert!(running().is_empty(), "a script whose only timer was cancelled ends");
        assert_eq!(run_now("return y"), "2");
        assert_eq!(run_now("return cancel(999999999), cancel('x')"), "false  false");
        // wait is refused in a handler, with a clear message
        run_now("after(0, function() wait(10) end)");
        frame();
        assert!(out_text().contains("wait: only in the script's own code"));
        // sleep is wait
        assert!(run_now("sleep(100) log('slept')").contains("running"));
        frame();
        assert!(!out_text().contains("slept"));
        fake::advance(150);
        frame();
        assert!(out_text().contains("slept"));
        fake::remove();
        shutdown();
    }

    #[test]
    fn on_key_sees_each_press_once() {
        let _s = fresh();
        fake::install();
        crate::console::take_out();
        run_now("presses = 0 on_key('f7', function() presses = presses + 1 end) on_key(0x61, function() presses = presses + 10 end)");
        key_event(0x76, true, false);
        key_event(0x76, true, false); // a repeat while held
        frame();
        key_event(0x76, false, false);
        key_event(0x76, true, true); // the console took it
        key_event(0x76, false, true);
        key_event(0x41, true, false); // not watched
        key_event(0x41, false, false);
        key_event(0x61, true, false);
        frame();
        key_event(0x61, false, false);
        assert_eq!(run_now("return presses"), "11");
        // the new run of t has no keys: the old t was ended, its keys went with it
        assert!(running().is_empty());
        assert!(run_now("on_key('nokey', function() end)").contains("not a key name"));
        for (name, vk) in [("F1", 0x70), ("F24", 0x87), ("k", 0x4b), ("7", 0x37), ("NUMPAD3", 0x63), ("space", 0x20), ("Up", 0x26), ("pagedown", 0x22)] {
            assert_eq!(Lua::new().create_string(name).map(|s| key_code(&Value::String(s))).unwrap(), Some(vk), "{name}");
        }
        assert_eq!(key_code(&Value::Integer(0)), None);
        assert_eq!(key_code(&Value::Integer(300)), None);
        key_event(0x1_0000, true, false);
        fake::remove();
        shutdown();
    }

    #[test]
    fn on_stop_runs_once_whatever_ends_the_script() {
        let _s = fresh();
        fake::install();
        crate::console::take_out();
        // stop() from a tick
        run_now("on_stop(function() log('cleanup 1') end) on_tick(function() stop() end)");
        frame();
        // an error
        submit("b".into(), "on_stop(function() log('cleanup 2') end) wait(0) error('boom')".into(), None);
        frame();
        frame();
        // the body simply ends (nothing else keeps it): on_stop still runs
        submit("c".into(), "on_stop(function() log('cleanup 3') end)".into(), None);
        frame();
        // /luastop
        submit("d".into(), "on_stop(function() log('cleanup 4') chat('heal') end) on_tick(function() end)".into(), None);
        frame();
        stop_all();
        frame();
        // run again under the same name
        submit("e".into(), "on_stop(function() log('cleanup 5') end) on_tick(function() end)".into(), None);
        frame();
        submit("e".into(), "return 1".into(), None);
        frame();
        // killed by the limits
        submit("f".into(), "on_stop(function() log('cleanup 6') end) on_tick(function() while true do end end)".into(), None);
        frame();
        let out = out_text();
        for n in 1..=6 {
            assert_eq!(out.matches(&format!("cleanup {n}")).count(), 1, "cleanup {n}: {out}");
        }
        fake::pump();
        assert!(fake::with(|f| f.lines.iter().any(|l| l.1 == "heal")), "a line queued in on_stop still runs");
        assert!(running().is_empty());
        // an on_stop cannot keep the script alive or wait
        run_now("on_stop(function() on_tick(function() end) end)");
        frame();
        assert!(running().is_empty());
        fake::remove();
        shutdown();
    }

    #[test]
    fn json_round_trips() {
        let _s = fresh();
        assert_eq!(run_now("return json.encode({1, 2, 'a'})"), "[1,2,\"a\"]");
        assert_eq!(run_now("return json.encode({b = 1, a = {true, false}, c = 'x\"\\n'})"), r#"{"a":[true,false],"b":1,"c":"x\"\n"}"#);
        assert_eq!(run_now("return json.encode({})"), "[]");
        assert_eq!(run_now("return json.encode(1.5), json.encode(2.0), json.encode(nil)"), "1.5  2  null");
        assert_eq!(run_now("local t = json.decode('{\"a\": [1, 2.5, \"x\\\\u00e9\"], \"b\": null, \"c\": true}') return t.a[1], t.a[2], t.a[3], t.b, t.c"), "1  2.5  xé  nil  true");
        assert_eq!(run_now("local p = json.decode(json.encode(vec3(1, 2, 3))) return p.x + p.y + p.z"), "6");
        assert_eq!(run_now("return json.decode('\"\\\\ud83d\\\\ude00\"')"), "\u{1f600}");
        for (code, want) in [
            ("json.encode(function() end)", "no JSON form"),
            ("json.encode(0/0)", "NaN"),
            ("local t = {} t.t = t json.encode(t)", "deeper"),
            ("json.encode({[true] = 1})", "key"),
            ("json.decode('{')", "json.decode"),
            ("json.decode('[1,]')", "json.decode"),
            ("json.decode('1 2')", "after the value"),
            ("json.decode(string.rep('[', 100))", "deeper"),
        ] {
            let out = run_now(code);
            assert!(out.contains("error") && out.contains(want), "{code}: {out}");
        }
        shutdown();
    }

    #[test]
    fn vec3_works_and_goes_to_natives() {
        let _s = fresh();
        assert_eq!(run_now("local a, b = vec3(1, 2, 3), vec3(4, 6, 3) return a:dist(b), (b - a):len(), tostring(a + b), tostring(a * 2), tostring(2 * a)"), "5  5  (5.00, 8.00, 6.00)  (2.00, 4.00, 6.00)  (2.00, 4.00, 6.00)");
        assert_eq!(run_now("return vec3(3, 4, 9):dist2d(vec3(0, 0, 0)), vec3({1, 2, 3}).z, vec3(1, 2, 3) == vec3(1, 2, 3)"), "5  3  true");
        assert_eq!(run_now("return vec3(1, 2, 3):unpack()"), "1  2  3");
        fake::install();
        run_now("native(0x1234, vec3(1, 2, 3), 5)");
        let calls = fake::with(|f| std::mem::take(&mut f.calls));
        let v = api::v3([1.0, 2.0, 3.0]);
        assert_eq!(calls, vec![(0x1234, vec![v[0], v[1], 5])]);
        assert_eq!(run_now("return unv3(v3(1, 2, 3)[1], v3(1, 2, 3)[2])"), "1  2  3");
        run_now("teleport(vec3(1, 2, 3))");
        assert_eq!(lock(&OUTBOX).last().map(|l| l.text.clone()), Some("tp 1.000 2.000 3.000".to_string()));
        assert!(run_now("teleport('a')").contains("needs x, y, z"));
        fake::remove();
        shutdown();
    }

    #[test]
    fn handlers_outside_a_script_are_refused() {
        let _s = fresh();
        let lua = new_lua().unwrap();
        let e = lua.load("on_tick(function() end)").exec().unwrap_err().to_string();
        assert!(e.contains("only a running script"), "{e}");
        assert!(lock(&NEW).is_empty());
    }

    // ---- the API document ---------------------------------------------------------------------

    /// Lua 5.4's own globals: everything else in a fresh state is this plugin's and must be in
    /// docs/LUA-API.md, as must every function in its tables.
    const LUA_STD: &[&str] = &[
        "_G", "_VERSION", "assert", "collectgarbage", "coroutine", "dofile", "error", "getmetatable", "io", "ipairs", "load", "loadfile", "math", "next", "os", "package", "pairs", "pcall", "print",
        "rawequal", "rawget", "rawlen", "rawset", "require", "select", "setmetatable", "string", "table", "tonumber", "tostring", "type", "utf8", "warn", "xpcall",
    ];

    /// Every name a script can use from this plugin: globals, and `table.field` for the functions
    /// in the plugin's tables.
    fn api_names() -> Vec<String> {
        let lua = new_lua().unwrap();
        let mut names = Vec::new();
        for p in lua.globals().pairs::<String, Value>() {
            let (k, v) = p.unwrap();
            if LUA_STD.contains(&k.as_str()) {
                continue;
            }
            if let Value::Table(t) = &v {
                for q in t.pairs::<String, Value>() {
                    let (f, fv) = q.unwrap();
                    if matches!(fv, Value::Function(_)) {
                        names.push(format!("{k}.{f}"));
                    }
                }
            }
            names.push(k);
        }
        // vec3 methods live in its metatable
        let m: mlua::Table = lua.load("return getmetatable(vec3(0, 0, 0))").eval().unwrap();
        for q in m.pairs::<String, Value>() {
            let (f, _) = q.unwrap();
            if !f.starts_with("__") {
                names.push(format!("vec3:{f}"));
            }
        }
        names.sort();
        names
    }

    /// The names the document's headings give: `### name(args)` with the name in backticks.
    fn doc_names(doc: &str) -> Vec<String> {
        doc.lines()
            .filter_map(|l| l.strip_prefix("### "))
            .flat_map(|h| h.split('`').skip(1).step_by(2).map(|c| c.split(['(', ' ']).next().unwrap_or("").to_string()).collect::<Vec<_>>())
            .filter(|n| !n.is_empty())
            .collect()
    }

    #[test]
    fn every_global_is_documented() {
        let _s = fresh();
        let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/LUA-API.md")).expect("docs/LUA-API.md");
        let have = doc_names(&doc);
        let names = api_names();
        assert!(names.len() > 30, "{names:?}");
        let missing: Vec<&String> = names.iter().filter(|n| !have.contains(n)).collect();
        assert!(missing.is_empty(), "missing from docs/LUA-API.md (a `### ` heading each): {missing:?}");
        let stale: Vec<&String> = have.iter().filter(|n| !names.contains(n) && !LUA_STD.contains(&n.split(['.', ':']).next().unwrap_or(""))).collect();
        assert!(stale.is_empty(), "documented but not in the API: {stale:?}");
        assert!(doc_names("### `a(x)` and `b.c(y)`\n### `d`") == ["a", "b.c", "d"]);
    }

    // ---- the example scripts ------------------------------------------------------------------

    /// Chat words no example may send: saves, mission skips, deletes, death and other things a
    /// player did not ask for.
    const FORBIDDEN: &[&str] = &["passmission", "skipobj", "kill", "dv", "delveh", "nosave", "unlock", "maxskills", "loadout save", "playas", "undress", "restore", "luastop", "save"];

    fn examples() -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts").join("examples");
        let mut v: Vec<(String, String)> = std::fs::read_dir(&dir)
            .expect("scripts/examples")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "lua"))
            .map(|p| (p.file_stem().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap()))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn every_example_runs_and_stops_cleanly() {
        let _s = fresh();
        let list = examples();
        assert!(list.len() >= 12, "{} examples", list.len());
        for (name, code) in list {
            let head: String = code.lines().take_while(|l| l.starts_with("--")).collect::<Vec<_>>().join("\n");
            for want in ["What it does", "How to run", "How to stop"] {
                assert!(head.contains(want), "{name}: the comment block needs \"{want}\"");
            }
            let d = with_dir(false);
            fake::install();
            crate::console::take_out();
            submit(format!("examples/{name}"), code.clone(), None);
            let mut yielded = false;
            for i in 0..80 {
                // the world changes under the script: a car, a waypoint, low health, keys
                fake::with(|f| {
                    f.vehicle = (20..60).contains(&i).then_some([3, 4]);
                    f.speed = if f.vehicle.is_some() { 20.0 } else { 0.0 };
                    f.pos = [i as f32 * 5.0, 100.0, 30.0];
                    f.health = if (40..45).contains(&i) { 60 } else { 200 };
                    f.waypoint = (i > 10).then_some([500.0, 600.0, 20.0]);
                    f.vehicles = vec![api::Nearby { handle: [5, 6], model: 1, pos: [1.0, 2.0, 3.0], dist: 9.0 }; (i / 3 % 4) as usize];
                });
                if i % 7 == 3 {
                    for vk in 1..0xff_u16 {
                        let (w, b) = bit(vk);
                        if WATCHED[w].load(Ordering::Relaxed) & b != 0 {
                            key_event(u32::from(vk), true, false);
                            key_event(u32::from(vk), false, false);
                        }
                    }
                }
                frame();
                fake::pump();
                fake::advance(250);
                yielded |= !running().is_empty();
            }
            assert!(yielded, "{name}: never yielded (it ran to the end in one go)");
            stop_all();
            frame();
            fake::pump();
            frame();
            assert!(running().is_empty(), "{name}: still running after /luastop");
            let out = out_text();
            if std::env::var_os("SHOW_EXAMPLES").is_some() {
                eprintln!("=== {name}
{out}
--- lines: {:?}", fake::with(|f| f.lines.clone()));
            }
            assert!(!out.trim().is_empty(), "{name}: wrote nothing");
            for bad in [" error", "ended:", "sandbox:"] {
                assert!(!out.contains(bad), "{name}: {bad} in the output:\n{out}");
            }
            let lines = fake::with(|f| f.lines.clone());
            for (_, l) in &lines {
                let word = l.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
                assert!(!FORBIDDEN.contains(&word.as_str()) && !l.contains(" force"), "{name}: sends {l:?}");
            }
            fake::remove();
            without_dir(d);
            lock(&OUTBOX).clear();
            lock(&REPLIES).clear();
            SKEW_MS.store(0, Ordering::Relaxed);
        }
        shutdown();
    }

    #[test]
    fn native_arguments_are_checked() {
        let _s = fresh();
        assert_eq!(run_now("native(0x1234, 1, 2.5, 'hadder', {7, 8}, 'f1.5', 'i-3', '0x10', true, nil)"), "t: ok");
        assert_eq!(run_now("native('0x6471F11FF69D8A77')"), "t: ok");
        for (code, want) in [
            ("native(1.5)", "integer or a hex string"),
            ("native('zz')", "bad hash"),
            ("native({})", "integer or a hex string"),
            ("native(1, 'abc')", "not a number"),
            ("native(1, 'fx')", "not a number"),
            ("native(1, function() end)", "cannot pass a function"),
            ("native(1, coroutine.create(function() end))", "cannot pass a thread"),
            ("local t = {} for i = 1, 40 do t[i] = i end native(1, t)", "32"),
            ("local t = {} t[1] = t native(1, t)", "tables inside tables"),
        ] {
            let out = run_now(code);
            assert!(out.contains("error") && out.contains(want), "{code}: {out}");
        }
        let many = format!("native(1, {}1)", "1, ".repeat(33));
        assert!(run_now(&many).contains("32"));
        assert_eq!(nat_arg("f1.5"), Ok(u64::from(1.5f32.to_bits())));
        assert_eq!(nat_arg("i-1"), Ok(u64::MAX));
        assert_eq!(nat_arg("18446744073709551615"), Ok(u64::MAX));
        assert_eq!(nat_arg("0xff"), Ok(255));
        assert!(nat_arg("h").is_err() && nat_arg("").is_err() && nat_arg("1.5").is_err());
        assert!(native_error(5, api::ERR_NO_NATIVE).contains("0x5"));
        assert!(hot("-- @hotreload\nlog(1)"));
        assert!(!hot("log(1)"));
        shutdown();
    }

    #[test]
    fn show_survives_tables_that_hold_themselves() {
        let _s = fresh();
        let out = run_now("local t = {1, 2} t[3] = t return t");
        assert_eq!(out, "{1, 2, {...}}");
        let out = run_now("local t = {} for i = 1, 100 do t[i] = i end return t");
        assert!(out.ends_with("50, ...}"), "{out}");
        shutdown();
    }

    #[test]
    fn show_prints_vectors_and_named_fields() {
        let _s = fresh();
        assert_eq!(run_now("return vec3(1, 2, 3)"), "(1.00, 2.00, 3.00)");
        assert_eq!(run_now("return {vec3(1, 2, 3)}"), "{(1.00, 2.00, 3.00)}");
        assert_eq!(run_now("return {b = 2, a = 'x'}"), "{a = x, b = 2}");
        assert_eq!(run_now("return {}"), "{}");
        shutdown();
    }

    #[test]
    fn script_paths_stay_inside() {
        for bad in ["", "  ", "..", "../x", "a/../../x", "a\\..\\x", "/etc/x", "\\\\server\\share\\x", "C:\\Windows\\x", "c:x", "x:y", "con", "CON.lua", "a/nul.txt", "com1", "LPT9.lua", "conin$", "a\0b"] {
            assert!(relative(bad).is_err(), "{bad:?}");
        }
        for (good, want) in [("x.lua", "x.lua"), ("autorun/x.lua", "autorun/x.lua"), ("a\\b.txt", "a/b.txt"), ("./a//b", "a/b"), ("console.txt", "console.txt"), ("com10.lua", "com10.lua")] {
            let p = relative(good).unwrap();
            assert_eq!(p.to_string_lossy().replace('\\', "/"), want);
        }
    }

    fn with_dir(open: bool) -> PathBuf {
        let d = crate::ws_api::scratch_dir().join(format!("altify_lua_sb_{}_{}", std::process::id(), open));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::write(d.join("lib").join("m.lua"), "return {v = 42}").unwrap();
        std::fs::write(d.join("data.txt"), "line1\nline2\n").unwrap();
        *lock(&TEST_DIR) = Some(d.clone());
        TEST_OPEN.store(open, Ordering::Relaxed);
        d
    }

    fn without_dir(d: PathBuf) {
        *lock(&TEST_DIR) = None;
        TEST_OPEN.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_sandbox_keeps_files_in_the_scripts_folder() {
        let _s = fresh();
        let d = with_dir(false);
        // inside: read, write, lines, require, dofile, remove, rename
        assert_eq!(run_now("local f = io.open('data.txt') local s = f:read('l') f:close() return s"), "line1");
        assert_eq!(run_now("local f = assert(io.open('out.txt', 'w')) f:write('hi') f:close() return io.lines('out.txt')()"), "hi");
        assert_eq!(run_now("return require('lib.m').v"), "42");
        assert_eq!(run_now("return dofile('lib/m.lua').v"), "42");
        assert_eq!(run_now("return os.rename('out.txt', 'out2.txt')"), "true");
        assert_eq!(run_now("return os.remove('out2.txt')"), "true");
        // outside: refused with a clear message
        for code in [
            "io.open('../x.txt', 'w')",
            "io.open('C:/Windows/win.ini')",
            "io.lines('/etc/passwd')",
            "io.input('..\\\\x')",
            "dofile('../evil.lua')",
            "loadfile('C:/x.lua')",
            "os.remove('../x')",
            "io.open('nul', 'w')",
        ] {
            let out = run_now(code);
            assert!(out.contains("sandbox"), "{code}: {out}");
        }
        assert!(run_now("return require('..x')").contains("error"));
        package_path_cannot_escape();
        // gone
        for f in ["os.execute", "os.exit", "os.getenv", "os.tmpname", "os.setlocale", "io.popen", "io.tmpfile", "package.loadlib"] {
            assert_eq!(run_now(&format!("return {f} == nil")), "true", "{f}");
        }
        assert!(run_now("io.read()").contains("no console input"));
        // the clock stays
        assert_eq!(run_now("return type(os.clock()) == 'number' and type(os.time()) == 'number'"), "true");
        // no bytecode, in any mode
        assert!(run_now("return select(2, load(string.dump(function() return 1 end), 'x', 'b'))").contains("binary"));
        assert_eq!(run_now("return load('return 5')()"), "5");
        assert_eq!(run_now("local e = {y = 3} return load('return y', 'c', 't', e)()"), "3", "an env still works");
        assert!(run_now("return load('return print', 'c', 'b', nil)()").contains("error"), "a nil env is passed on (a nil _ENV, not the globals)");
        // the helpers are not left for scripts
        assert_eq!(run_now("return __ws_path == nil and __ws_killed == nil"), "true");
        without_dir(d);
        shutdown();
    }

    fn package_path_cannot_escape() {
        assert!(run_now("package.path = 'C:/?.lua' return require('nothing_here_at_all')").contains("error"));
        assert!(run_now("package.cpath = 'C:/?.dll' return require('nothing_here_at_all')").contains("error"));
    }

    #[test]
    fn sandbox_off_opens_io_and_os() {
        let _s = fresh();
        let d = with_dir(true);
        assert_eq!(run_now("return os.getenv ~= nil and io.popen ~= nil and os.execute ~= nil"), "true");
        assert_eq!(run_now("return os.exit == nil"), "true", "never closes the game");
        let outside = d.parent().unwrap().join(format!("altify_lua_outside_{}.txt", std::process::id()));
        let p = outside.to_string_lossy().replace('\\', "/");
        assert_eq!(run_now(&format!("local f = assert(io.open('{p}', 'w')) f:write('x') f:close() return true")), "true");
        assert!(outside.exists());
        let _ = std::fs::remove_file(outside);
        assert!(run_now("return select(2, load(string.dump(function() return 1 end)))").contains("binary"), "still no bytecode");
        without_dir(d);
        shutdown();
    }

    #[test]
    fn a_poisoned_state_starts_fresh() {
        let _s = fresh();
        run_now("x = 1");
        let _ = std::thread::spawn(|| {
            let _g = RT.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(RT.is_poisoned());
        assert_eq!(run_now("x"), "nil");
        assert!(!RT.is_poisoned());
        shutdown();
    }

    #[test]
    fn script_files_are_capped() {
        let _s = fresh();
        let d = with_dir(false);
        std::fs::write(d.join("big.lua"), vec![b'-'; MAX_SCRIPT_FILE as usize + 1]).unwrap();
        assert!(read_script(&d.join("big.lua")).unwrap_err().contains("more than"));
        assert!(read_script(&d.join("none.lua")).unwrap_err().contains("no "));
        assert_eq!(script_path("autorun/x").unwrap(), d.join("autorun").join("x.lua"));
        assert!(script_path("../x").is_none() && script_path("C:\\x").is_none());
        without_dir(d);
        shutdown();
    }
}

/// Tests: a fake host that answers the natives the helpers use, records every native call and
/// every chat or devcmd line, and plays the player, the waypoint and what is nearby.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    pub struct Fake {
        pub calls: Vec<(u64, Vec<u64>)>,
        pub lines: Vec<(u32, String)>,
        /// The host's memory read of the player works.
        pub mem: bool,
        pub pos: [f32; 3],
        pub vehicle: Option<[u64; 2]>,
        pub health: u32,
        pub max_health: u32,
        pub speed: f32,
        pub waypoint: Option<[f32; 3]>,
        pub peds: Vec<api::Nearby>,
        pub vehicles: Vec<api::Nearby>,
    }

    static FAKE: Mutex<Option<Fake>> = Mutex::new(None);

    pub fn install() {
        *lock(&FAKE) = Some(Fake { calls: Vec::new(), lines: Vec::new(), mem: true, pos: [0.0; 3], vehicle: None, health: 200, max_health: 200, speed: 0.0, waypoint: None, peds: Vec::new(), vehicles: Vec::new() });
    }

    pub fn remove() {
        *lock(&FAKE) = None;
    }

    /// Changes or reads the fake (installed).
    pub fn with<R>(f: impl FnOnce(&mut Fake) -> R) -> R {
        f(lock(&FAKE).as_mut().expect("fake::install first"))
    }

    pub fn advance(ms: u64) {
        SKEW_MS.fetch_add(ms, Ordering::Relaxed);
    }

    pub(super) fn native(id: u64, args: &[u64]) -> Option<[u64; 4]> {
        let mut g = lock(&FAKE);
        let f = g.as_mut()?;
        f.calls.push((id, args.to_vec()));
        let v = |p: [f32; 3]| {
            let v = api::v3(p);
            [v[0], v[1], 0, 0]
        };
        Some(match id {
            PLAYER_PED_ID => [7, 8, 0, 0],
            GET_ENTITY_COORDS => v(f.pos),
            GET_ENTITY_HEALTH => [u64::from(f.health), 0, 0, 0],
            GET_PED_MAX_HEALTH => [u64::from(f.max_health), 0, 0, 0],
            GET_ENTITY_SPEED => [u64::from(f.speed.to_bits()), 0, 0, 0],
            GET_VEHICLE_PED_IS_USING => f.vehicle.map_or([0; 4], |h| [h[0], h[1], 0, 0]),
            IS_WAYPOINT_ACTIVE => [u64::from(f.waypoint.is_some()), 0, 0, 0],
            GET_WAYPOINT_COORDS => f.waypoint.map_or([0; 4], v),
            _ => [0; 4],
        })
    }

    pub(super) fn player() -> Option<api::Player> {
        let g = lock(&FAKE);
        let f = g.as_ref()?;
        f.mem.then(|| api::Player { ped: 1, vehicle: u64::from(f.vehicle.is_some()), pos: f.pos })
    }

    pub(super) fn nearby(kind: u32, _at: [f32; 3], _r: f32, max: usize) -> Option<Vec<api::Nearby>> {
        let g = lock(&FAKE);
        let f = g.as_ref()?;
        let mut v = if kind == api::NEARBY_PEDS { f.peds.clone() } else { f.vehicles.clone() };
        v.truncate(max);
        Some(v)
    }

    /// The worker: runs the queued lines (recorded), with the trainer's kind of replies.
    pub fn pump() {
        run_lines(|kind, line| {
            with(|f| f.lines.push((kind, line.to_string())));
            match line.trim() {
                "weather" => "weather: Game, Sunny, Clear".to_string(),
                l if l.starts_with("event running") => "event scripts running: 1".to_string(),
                l => format!("ok: {l}"),
            }
        });
    }
}
