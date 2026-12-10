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
//! API: native(hash, ...), log(...), print(...), wait(ms), player(), ped_coords(ped),
//! teleport(x, y, z), devcmd(text), joaat(name), v3(x, y, z), asfloat(n), on_tick(fn), stop().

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
    arm();
    drop(r);
    disarm();
    n
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// The script whose code runs right now (script thread only): on_tick and stop act on it.
static CURRENT: AtomicU64 = AtomicU64::new(0);
static AUTORUN_DONE: AtomicBool = AtomicBool::new(false);

struct Script {
    id: u64,
    name: String,
    co: Thread,
    wake: Instant,
    /// Waiting on the worker for this devcmd reply.
    awaiting: bool,
    ticks: Vec<RegistryKey>,
    stopped: bool,
    first: Option<mpsc::Sender<String>>,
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
/// devcmd lines scripts wait on: (script id, line), for the worker.
static OUTBOX: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
static REPLIES: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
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

const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;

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
    g.set(
        "on_tick",
        lua.create_function(|lua, f: Function| {
            // the frame moves it to the script running now (as_script)
            let t = match lua.named_registry_value::<Option<mlua::Table>>("ws_ticks_new")? {
                Some(t) => t,
                None => lua.create_table()?,
            };
            t.push(f)?;
            lua.set_named_registry_value("ws_ticks_new", t)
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
    g.set("__ws_scripts", scripts_dir().map(|d| d.to_string_lossy().into_owned()))?;
    lua.load(PRELUDE).set_name("=altify").exec()
}

/// Lua side of the API, the limits and the sandbox. Runs once per state, before any script.
const PRELUDE: &str = r#"
local killed, path, sandbox, scripts = __ws_killed, __ws_path, __ws_sandbox, __ws_scripts
__ws_killed, __ws_path, __ws_sandbox, __ws_scripts = nil, nil, nil, nil
local _error, _select, _type, _tostring, _concat, _log = error, select, type, tostring, table.concat, log

function wait(ms) return coroutine.yield("wait", tonumber(ms) or 0) end
function devcmd(text) return coroutine.yield("devcmd", tostring(text)) end
function teleport(x, y, z) return devcmd(string.format("tp %.3f %.3f %.3f", x, y, z)) end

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
        return;
    }
    for r in reqs {
        match r {
            Req::Stop(None) => {
                if let Some(old) = rt.take() {
                    let n = drop_state(old);
                    log!("lua: stopped {n} script(s), the Lua state is fresh at the next run");
                }
            }
            Req::Stop(Some(name)) => {
                if let Some(rt) = rt.as_mut() {
                    let n = rt.scripts.len();
                    rt.scripts.retain(|s| s.name != name);
                    if n != rt.scripts.len() {
                        log!("lua: stopped {} script(s)", n - rt.scripts.len());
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
                r.scripts.retain(|s| s.name != name);
                start(r, name, &code, first);
            }
        }
    }
    let Some(r) = rt.as_mut() else {
        lock(&RUNNING).clear();
        return;
    };
    let now = Instant::now();
    let mut replies = std::mem::take(&mut *lock(&REPLIES));
    // a different script first each frame, so one that is always slow does not starve the rest
    if r.scripts.len() > 1 {
        r.scripts.rotate_left(1);
    }
    let mut i = 0;
    while i < r.scripts.len() {
        if now.elapsed() > FRAME_LIMIT {
            break;
        }
        let s = &mut r.scripts[i];
        let has_reply = replies.iter().position(|(id, _)| *id == s.id);
        let due = s.co.status() == ThreadStatus::Resumable && if s.awaiting { has_reply.is_some() } else { s.wake <= now };
        if due {
            let reply = has_reply.filter(|_| s.awaiting).map(|at| replies.swap_remove(at).1);
            let arg = reply.map_or(Value::Nil, |t| r.lua.create_string(&t).map_or(Value::Nil, Value::String));
            step(&r.lua, &mut r.scripts[i], arg);
        }
        let s = &mut r.scripts[i];
        if !s.stopped {
            run_ticks(&r.lua, s);
        }
        let s = &r.scripts[i];
        if s.stopped || (s.co.status() != ThreadStatus::Resumable && s.ticks.is_empty()) {
            let s = r.scripts.remove(i);
            for k in s.ticks {
                let _ = r.lua.remove_registry_value(k);
            }
        } else {
            i += 1;
        }
    }
    // replies for scripts this frame did not get to wait for the next one
    replies.retain(|(id, _)| r.scripts.iter().any(|s| s.id == *id));
    lock(&REPLIES).extend(replies);
    // finalizers run here: under the limits like any script code
    arm();
    let _ = r.lua.gc_step();
    disarm();
    *lock(&RUNNING) = r.scripts.iter().map(|s| s.name.clone()).collect();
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
    let mut s = Script { id, name, co, wake: Instant::now(), awaiting: false, ticks: Vec::new(), stopped: false, first };
    step(&r.lua, &mut s, Value::Nil);
    if !s.stopped && (s.co.status() == ThreadStatus::Resumable || !s.ticks.is_empty()) {
        r.scripts.push(s);
    }
}

/// Runs `f` as script `s` under a fresh instruction budget and time limit, then takes any
/// on_tick it added. A script the limits ended is ended whatever `f` returned.
fn as_script<R>(lua: &Lua, s: &mut Script, f: impl FnOnce() -> mlua::Result<R>) -> Option<R> {
    CURRENT.store(s.id, Ordering::Relaxed);
    let _ = lua.unset_named_registry_value("ws_stop");
    arm();
    let out = f();
    let killed = disarm();
    CURRENT.store(0, Ordering::Relaxed);
    if let Ok(Some(t)) = lua.named_registry_value::<Option<mlua::Table>>("ws_ticks_new") {
        for f in t.sequence_values::<Function>().flatten() {
            if let Ok(k) = lua.create_registry_value(f) {
                s.ticks.push(k);
            }
        }
        let _ = lua.unset_named_registry_value("ws_ticks_new");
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
    s.awaiting = false;
    let co = s.co.clone();
    let Some(out) = as_script(lua, s, || co.resume::<MultiValue>(arg)) else { return };
    if co.status() == ThreadStatus::Resumable {
        // a yield: ("wait", ms) or ("devcmd", text)
        let v: Vec<Value> = out.into_iter().collect();
        match (v.first().and_then(|k| k.as_string().and_then(|k| k.to_str().ok().map(|k| k.to_string()))).as_deref(), v.get(1)) {
            (Some("devcmd"), Some(Value::String(t))) => {
                s.awaiting = true;
                lock(&OUTBOX).push((s.id, t.to_string_lossy()));
            }
            (Some("wait"), w) => {
                let ms = w.and_then(|w| w.as_f64().or_else(|| w.as_i64().map(|i| i as f64))).filter(|m| !m.is_nan()).unwrap_or(0.0).clamp(0.0, 86_400_000.0);
                s.wake = Instant::now() + Duration::from_millis(ms as u64);
            }
            _ => s.wake = Instant::now(),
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

fn run_ticks(lua: &Lua, s: &mut Script) {
    let fs: Vec<Function> = s.ticks.iter().filter_map(|k| lua.registry_value(k).ok()).collect();
    for f in fs {
        if as_script(lua, s, || f.call::<()>(())).is_none() {
            return;
        }
    }
}

/// A result for the output: tables one level deep and at most 50 items (a table may hold itself).
fn show(v: &Value, depth: usize) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::String(s) => s.to_string_lossy(),
        Value::Table(_) if depth > 0 => "{...}".into(),
        Value::Table(t) => {
            let mut items: Vec<String> = t.sequence_values::<Value>().flatten().take(51).map(|x| show(&x, depth + 1)).collect();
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

/// Worker tick (the plugin's thread): autorun once, devcmd lines scripts wait on, hot reload.
pub fn tick() {
    let Some(h) = host() else { return };
    if !AUTORUN_DONE.swap(true, Ordering::Relaxed) {
        autorun();
    }
    let lines = std::mem::take(&mut *lock(&OUTBOX));
    for (id, line) in lines {
        let out = crate::guard("lua devcmd", || h.run_line(api::LINE_DEVCMD, &line));
        log!("lua devcmd: {line} -> {}", out.replace('\n', " | "));
        lock(&REPLIES).push((id, out));
    }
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
        let (id, line) = lock(&OUTBOX).pop().unwrap();
        assert_eq!(line, "racers 1");
        lock(&REPLIES).push((id, "ok racers".into()));
        frame();
        assert!(running().is_empty());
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
