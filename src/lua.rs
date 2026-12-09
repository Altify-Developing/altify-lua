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
//! Safety: a per-resume instruction budget (a Lua count hook) ends a script that runs too long
//! in one frame (an endless loop errors instead of freezing the game); every error goes to the
//! chat log and worldsmith.log and ends only that script. `shutdown` drops the whole state at
//! plugin unload, after the host stopped calling the tick.
//!
//! API: native(hash, ...), log(...), wait(ms), player(), ped_coords(ped), teleport(x, y, z),
//! devcmd(text), joaat(name), v3(x, y, z), asfloat(n), on_tick(fn), stop().


use crate::ws_api::{self as api, host};
use mlua::thread::ThreadStatus;
use mlua::{Function, HookTriggers, Lua, MultiValue, RegistryKey, Thread, Value, Variadic, VmState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// Lua VM instructions one resume (or one on_tick call) may run before it is ended.
pub const BUDGET: u64 = 2_000_000;
const HOOK_EVERY: u32 = 1000;
/// A file whose first lines carry this word re-runs when it changes.
const HOT_FLAG: &str = "@hotreload";
const ONE_LINER_WAIT: Duration = Duration::from_secs(2);

static USED: AtomicU64 = AtomicU64::new(0);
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
    Stop(Option<String>),
}

static RT: Mutex<Option<Rt>> = Mutex::new(None);
static INBOX: Mutex<Vec<Req>> = Mutex::new(Vec::new());
/// devcmd lines scripts wait on: (script id, line), for the worker.
static OUTBOX: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
static REPLIES: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
/// Hot-reload files: path -> (script name, last modified).
static WATCH: Mutex<Vec<(PathBuf, String, Option<SystemTime>)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn say(text: &str) {
    log!("lua: {text}");
    if let Some(h) = host() {
        h.say(text);
    }
    crate::console::push(text);
}

pub fn scripts_dir() -> Option<PathBuf> {
    host().map(|h| h.data_dir().join("scripts")).filter(|d| d.parent().is_some_and(|p| !p.as_os_str().is_empty()))
}

const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;

/// The host is there and takes script-thread work.
fn ready() -> bool {
    host().is_some()
}

// ---------------------------------------------------------------------------------------------
// API

fn slot(v: &Value, out: &mut Vec<u64>) -> mlua::Result<()> {
    match v {
        Value::Nil => out.push(0),
        Value::Boolean(b) => out.push(u64::from(*b)),
        Value::Integer(i) => out.push(*i as u64),
        Value::Number(f) => out.push(u64::from((*f as f32).to_bits())),
        // the `nat` devcmd prefixes: f1.0 float, i3 int, hname joaat
        Value::String(s) => out.push(nat_arg(&s.to_str()?)),
        // entities ({h0, h1} from player()) and v3(x, y, z) take more than one slot
        Value::Table(t) => {
            for x in t.sequence_values::<Value>() {
                slot(&x?, out)?;
            }
        }
        other => return Err(mlua::Error::runtime(format!("native: cannot pass a {}", other.type_name()))),
    }
    Ok(())
}

pub(crate) fn nat_arg(x: &str) -> u64 {
    match x.split_at_checked(1) {
        Some(("f", v)) => u64::from(v.parse::<f32>().unwrap_or(0.0).to_bits()),
        Some(("h", v)) => u64::from(api::joaat(v)),
        Some(("i", v)) => v.parse::<i64>().unwrap_or(0) as u64,
        _ => x.parse::<i64>().unwrap_or(0) as u64,
    }
}

fn call_native(id: u64, args: &[u64]) -> mlua::Result<Option<[u64; 4]>> {
    if args.len() > 32 {
        return Err(mlua::Error::runtime("native: more than 32 argument slots"));
    }
    // no host (tests): nothing to call
    let Some(h) = host() else { return Ok(None) };
    if !h.on_script_thread() {
        return Err(mlua::Error::runtime("native: not on the game script thread"));
    }
    Ok(h.native(id, args).ok())
}

fn player_handle() -> mlua::Result<Option<[u64; 2]>> {
    Ok(call_native(PLAYER_PED_ID, &[])?.map(|r| [r[0], r[1]]))
}

fn install_api(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    g.set(
        "native",
        lua.create_function(|_, (hash, rest): (Value, MultiValue)| {
            let id = match hash {
                Value::Integer(i) => i as u64,
                Value::String(s) => u64::from_str_radix(s.to_str()?.trim_start_matches("0x"), 16).map_err(|_| mlua::Error::runtime("native: bad hash"))?,
                _ => return Err(mlua::Error::runtime("native: hash must be an integer or hex string")),
            };
            let mut a = Vec::new();
            for v in rest.iter() {
                slot(v, &mut a)?;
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
                Some(p) => slot(&p, &mut a)?,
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
    // os.exit would take the game down
    if let Ok(os) = g.get::<mlua::Table>("os") {
        os.set("exit", Value::Nil)?;
    }
    lua.load(
        r#"
        function wait(ms) return coroutine.yield("wait", tonumber(ms) or 0) end
        function devcmd(text) return coroutine.yield("devcmd", tostring(text)) end
        function teleport(x, y, z) return devcmd(string.format("tp %.3f %.3f %.3f", x, y, z)) end
        "#,
    )
    .set_name("=worldsmith")
    .exec()
}

fn new_lua() -> mlua::Result<Lua> {
    let lua = Lua::new();
    lua.set_global_hook(HookTriggers::new().every_nth_instruction(HOOK_EVERY), |_, _| {
        if USED.fetch_add(u64::from(HOOK_EVERY), Ordering::Relaxed) + u64::from(HOOK_EVERY) > BUDGET {
            return Err(mlua::Error::runtime(format!("instruction budget ({BUDGET}) used up in one frame: ended (endless loop? add wait())")));
        }
        Ok(VmState::Continue)
    })?;
    install_api(&lua)?;
    Ok(lua)
}

// ---------------------------------------------------------------------------------------------
// script thread

/// Per frame on the game script thread (the plugin's on_tick, under its panic guard).
pub fn frame() {
    let reqs = std::mem::take(&mut *lock(&INBOX));
    let idle = reqs.is_empty();
    let Ok(mut rt) = RT.try_lock() else { return };
    if idle && rt.as_ref().is_none_or(|r| r.scripts.is_empty()) {
        return;
    }
    for r in reqs {
        match r {
            Req::Stop(name) => {
                if let Some(rt) = rt.as_mut() {
                    let n = rt.scripts.len();
                    rt.scripts.retain(|s| name.as_ref().is_some_and(|w| *w != s.name));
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
                let r = rt.as_mut().unwrap();
                r.scripts.retain(|s| s.name != name);
                start(r, name, &code, first);
            }
        }
    }
    let Some(r) = rt.as_mut() else { return };
    let now = Instant::now();
    let replies = std::mem::take(&mut *lock(&REPLIES));
    let mut i = 0;
    while i < r.scripts.len() {
        let reply = replies.iter().find(|(id, _)| *id == r.scripts[i].id).map(|x| x.1.clone());
        let s = &mut r.scripts[i];
        let due = s.co.status() == ThreadStatus::Resumable && if s.awaiting { reply.is_some() } else { s.wake <= now };
        if due {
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
    let _ = r.lua.gc_step();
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

/// Runs `f` as script `s` under a fresh instruction budget, then takes any on_tick it added.
fn as_script<R>(lua: &Lua, s: &mut Script, f: impl FnOnce() -> mlua::Result<R>) -> Option<R> {
    CURRENT.store(s.id, Ordering::Relaxed);
    USED.store(0, Ordering::Relaxed);
    let _ = lua.unset_named_registry_value("ws_stop");
    let out = f();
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
                let ms = w.and_then(|w| w.as_f64().or_else(|| w.as_i64().map(|i| i as f64))).unwrap_or(0.0).clamp(0.0, 86_400_000.0);
                s.wake = Instant::now() + Duration::from_millis(ms as u64);
            }
            _ => s.wake = Instant::now(),
        }
        let m = format!("{} running (#{})", s.name, s.id);
        report_first(s, m);
    } else {
        let shown: Vec<String> = out.iter().map(show).collect();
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

fn show(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::String(s) => s.to_string_lossy(),
        Value::Table(t) => {
            let items: Vec<String> = t.sequence_values::<Value>().flatten().map(|x| show(&x)).collect();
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
    let name = name.trim().trim_end_matches(".lua");
    if name.is_empty() || name.contains("..") {
        return None;
    }
    Some(scripts_dir()?.join(format!("{name}.lua")))
}

fn hot(code: &str) -> bool {
    code.lines().take(5).any(|l| l.trim_start().starts_with("--") && l.contains(HOT_FLAG))
}

fn run_path(path: &Path, name: String, first: Option<mpsc::Sender<String>>) -> Result<(), String> {
    let code = std::fs::read_to_string(path).map_err(|e| format!("lua: cannot read {}: {e}", path.display()))?;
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
    let Some(path) = file_for(name) else { return "usage: luarun <file> (scripts\\<file>.lua)".into() };
    if !path.exists() {
        return format!("lua: no {}", path.display());
    }
    if !ready() {
        return "lua: the game script thread is not hooked yet".into();
    }
    let (tx, rx) = mpsc::channel();
    let stem = path.file_stem().map_or_else(|| name.to_string(), |s| s.to_string_lossy().into_owned());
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

/// chat `/luastop`: every script ends (hot-reload watches too).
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
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lua"))).collect();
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
    let n = lock(&RT).take().map_or(0, |r| r.scripts.len());
    AUTORUN_DONE.store(false, Ordering::Relaxed);
    if n > 0 {
        log!("lua: unloaded {n} script(s)");
    }
}

pub fn running() -> Vec<String> {
    lock(&RT).as_ref().map(|r| r.scripts.iter().map(|s| s.name.clone()).collect()).unwrap_or_default()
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

    #[test]
    fn expressions_return_their_value() {
        let _s = lock(&SERIAL);
        shutdown();
        assert_eq!(run_now("1 + 2"), "3");
        assert_eq!(run_now("joaat('adder')"), format!("{}", api::joaat("adder")));
        assert_eq!(run_now("local x = 5"), "t: ok");
        shutdown();
    }

    #[test]
    fn endless_loop_hits_the_budget() {
        let _s = lock(&SERIAL);
        shutdown();
        let out = run_now("while true do end");
        assert!(out.contains("budget"), "{out}");
        // the state still works after
        assert_eq!(run_now("2 * 2"), "4");
        shutdown();
    }

    #[test]
    fn errors_do_not_panic_and_wait_yields() {
        let _s = lock(&SERIAL);
        shutdown();
        assert!(run_now("error('boom')").contains("boom"));
        assert!(run_now("wait(10) return 1").contains("running"));
        assert_eq!(running(), vec!["t".to_string()]);
        std::thread::sleep(Duration::from_millis(20));
        frame();
        assert!(running().is_empty());
        shutdown();
    }

    #[test]
    fn on_tick_runs_until_stop() {
        let _s = lock(&SERIAL);
        shutdown();
        run_now("n = 0 on_tick(function() n = n + 1 if n >= 3 then stop() end end)");
        for _ in 0..5 {
            frame();
        }
        assert!(running().is_empty());
        assert_eq!(run_now("n"), "3");
        shutdown();
    }

    #[test]
    fn devcmd_yields_to_the_worker() {
        let _s = lock(&SERIAL);
        shutdown();
        assert!(run_now("return devcmd('racers 1')").contains("running"));
        let (id, line) = lock(&OUTBOX).pop().unwrap();
        assert_eq!(line, "racers 1");
        lock(&REPLIES).push((id, "ok racers".into()));
        frame();
        assert!(running().is_empty());
        shutdown();
    }

    #[test]
    fn native_off_thread_hook_is_nil_and_args_pack() {
        let _s = lock(&SERIAL);
        shutdown();
        assert_eq!(run_now("native(0x1234, 1, 2.5, 'hadder', {7, 8})"), "t: ok");
        assert_eq!(nat_arg("f1.5"), u64::from(1.5f32.to_bits()));
        assert_eq!(nat_arg("i-1"), u64::MAX);
        assert!(hot("-- @hotreload\nlog(1)"));
        assert!(!hot("log(1)"));
        shutdown();
    }
}
