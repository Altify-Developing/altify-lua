# Altify Lua Executor

A plugin for worldsmith-expanded that runs Lua 5.4 scripts inside the game and adds an in-game
Lua console. Scripts can call game natives on the game's script thread, wait between frames, run
worldsmith chat and dev commands, and teleport the player. Meant as a testing tool: single
player, local only.

## Requirements

- worldsmith-expanded with the plugin API, ABI 1.x. The plugin is built against the 1.0 part of
  the table, so any 1.x core loads it (the current core is 1.9).
- A core of another major version: the plugin refuses to load. A 1.x core whose table is too
  short gets the reason in worldsmith.log ("Altify Lua Executor not loaded: ..."); Menu > Plugins
  then shows "not loaded".

## Install

1. Build `altify_lua.dll` (below) or take it from the Actions page.
2. Put it in `mods\worldsmith\plugins\` (make the folder if it is missing).
3. Start the game. Menu > Plugins lists "Altify Lua Executor" with its version.

Remove the DLL to uninstall. Your scripts stay in `mods\worldsmith\scripts\`.

## Commands

- `/lua <code>` (chat) or `lua <code>` (devcmd): run a line of Lua; an expression shows its value.
- `/luarun <file>`: run `scripts\<file>.lua` (`autorun/x` for a file in `scripts\autorun\`).
- `/luastop`: stop every script and drop the Lua state; the next run starts a fresh state (and
  reads the `sandbox` setting again). Globals from earlier one-liners are gone after it.
- `/luaconsole`: open or close the console.
- `/luakey`: show the console key. `/luakey next` (or any word but `off` and `show`): the next F
  key the worldsmith menu and other plugins (the map's F2) do not use. `/luakey off`: no key.

## Keys

F4 opens and closes the console unless changed. It opens only when the worldsmith menu, the chat
and other plugin overlays (the map) are closed. While open the console takes every key except
Alt combinations and the Windows keys. A key that was already held when it opened still reaches
the game when it is let go.

In the console:

- Ctrl+Enter or F5: run the editor's text (as the open file's name plus " (editor)", or
  "console").
- Ctrl+R: run the file selected in the list. Ctrl+O: load it into the editor.
- Ctrl+S: save the editor to its file, or to a new `scratchN.lua`.
- Ctrl+. (period): stop every script (as `/luastop`). Ctrl+L: clear the output.
- Ctrl+Tab and Ctrl+Shift+Tab: next and previous pane. Tab in the list or output pane, and
  Shift+Tab anywhere, also switch panes; Tab in the editor puts in four spaces.
- Ctrl+Page Up and Ctrl+Page Down: scroll the output from any pane.
- Editor: typing (US layout), Enter (keeps the indent), Backspace, Delete, arrows, Home (column 0, or the
  indent when already at column 0), End, Page Up and Page Down.
- List: Up, Down, Page Up, Page Down, Home, End, Enter loads the file.
- Output: Up and Page Up back, Down and Page Down forward, End to the newest line.
- Esc closes the console.

## Lua API

The full API, with signatures, examples, errors, limits and the sandbox, is in
[docs/LUA-API.md](docs/LUA-API.md). In short:

- `native(hash, ...)`: a game native on the script thread. `log(...)` (and `print`): a line in
  the console, the chat and worldsmith.log.
- `wait(ms)` / `sleep(ms)`, `now()`.
- `chat(line)`: a trainer chat command and its reply; `devcmd(line)`: a dev command line;
  `teleport(x, y, z)`.
- `player.ped()`, `player.pos()`, `player.vehicle()`, `player.in_vehicle()`, `player.health()`,
  `player.speed()`, `waypoint()`, `nearby.vehicles(r)`, `nearby.peds(r)`, `ped_coords([ped])`.
- `on_tick(fn)`, `every(ms, fn)`, `after(ms, fn)`, `on_key(key, fn)`, `on_stop(fn)`, `cancel(id)`,
  `stop()`.
- `vec3(x, y, z)`, `json.encode`, `json.decode`, `joaat`, `v3`, `unv3`, `asfloat`.

Example:

```lua
-- @hotreload
local home = player.pos()
on_key("F6", function() teleport(home) end)
every(1000, function()
    if player.in_vehicle() then log(string.format("%.0f km/h", player.speed() * 3.6)) end
end)
```

## Example scripts

[scripts/examples](scripts/examples) has 13 scripts to copy from: a template with cleanup,
teleport to the waypoint on a key, a speedometer, spawn a car, cycle the weather, a race timer,
heal when health is low, a "follow me" companion, start an event and report on it, a number pad
menu, save and restore a position, count nearby vehicles, and a position log. Copy the folder to
`modsworldsmithscriptsxamples` and run one with `/luarun examples/<name>`. Each file starts
with what it does and how to run and stop it. None saves the game.

## Scripts

- In `mods\worldsmith\scripts\*.lua`; everything in `scripts\autorun\` runs once after load.
- A file with `-- @hotreload` in its first five lines runs again whenever it is saved.
- Script files larger than 4 MiB are not run or loaded.

## Limits

- One resume of a script (or one handler call: `on_tick`, `every`, `after`, `on_key`,
  `on_stop`) may run 2,000,000 Lua instructions and 100 ms. Past either, the script is ended with "ended: ..." in the output. `pcall`, `xpcall`,
  `coroutine.resume` and `coroutine.wrap` pass this on instead of catching it, so
  `while true do pcall(f) end` is ended too.
- After 200 ms of Lua in one frame the other scripts wait for the next frame (a different script
  goes first each frame).
- The Lua state may hold 256 MiB; past that the allocating script gets a memory error.
- `setmetatable` refuses a metatable with `__gc`: Lua runs finalizers with hooks switched off, so
  an endless one could not be ended and would hang the game.
- The limits are checked every 100 Lua instructions. A single C call that never returns (a very
  slow `string.find` pattern on a long string) is not interrupted.

## Sandbox

The default, decided for a testing tool:

- `io.open`, `io.lines`, `io.input`, `io.output`, `loadfile`, `dofile`, `os.remove`, `os.rename`
  and `require` reach files under `mods\worldsmith\scripts\` only. Paths are relative to that
  folder; `..`, drive letters, `\\server` paths, streams (`:`) and device names (`CON`, `NUL`,
  `COM1` and so on) are refused with a "sandbox:" error. `require("lib.m")` loads
  `scripts\lib\m.lua`; `package.path` and `package.cpath` are not used.
- Gone: `io.popen`, `io.tmpfile`, `io.read`, `os.execute`, `os.exit`, `os.getenv`, `os.tmpname`,
  `os.setlocale`, `package.loadlib`. The `debug` library is not loaded. `os.clock`, `os.time`,
  `os.date` and `os.difftime` stay.
- In every mode `load` and `loadfile` take source text only (precompiled chunks can crash the
  VM), and `os.exit` is gone (it would close the game).

To open it: add `sandbox=off` to `mods\worldsmith\plugins\altify_lua.settings.txt` (the same file
that holds `key=0x73`), then `/luastop` or restart. With it off, `io` and `os` are complete
(`os.execute`, `io.popen`, any path) except `os.exit`.

## Files

| File | Notes |
| --- | --- |
| `mods\worldsmith\plugins\altify_lua.dll` | the plugin |
| `mods\worldsmith\plugins\altify_lua.settings.txt` | `key=0x73` (F1 to F12 as 0x70 to 0x7b, 0 off), `sandbox=off` (optional); written by the trainer |
| `mods\worldsmith\scripts\` | your scripts; the console saves here |
| `mods\worldsmith\luaconsole.txt` | read once for the key if the settings file has none (older worldsmith) |

## Build and test

```
cargo test --release
cargo build --release
```

The DLL is `target\release\altify_lua.dll`. Windows x64, Rust stable, edition 2024. Set
`WS_PLUGIN_RS` to a worldsmith `core/src/plugin.rs` and `cargo test` also compares this plugin's
copy of the ABI with the host's source, field by field.

## What is verified and what is not

Verified by unit tests (47, no game needed):

- The ABI copy (offsets, and the host source with `WS_PLUGIN_RS`), version negotiation and the
  refusal message.
- Endless loops end, also inside `pcall`, `xpcall`, coroutines, `table.sort` and `string.gsub`
  callbacks and metamethods, and in `on_tick`; slow C calls hit the time limit; the memory limit;
  the state keeps working after each; `__gc` metatables refused.
- Errors from scripts, ticks and syntax reach the output pane; `print` and `io.write` do too.
- Native argument packing and every refusal listed above.
- The sandbox: reads, writes, `require` and `dofile` inside the scripts folder; every escape
  listed above refused; the removed functions gone; bytecode refused; `sandbox=off` opening it.
- Script paths, file size caps, a state broken by a panic starting fresh, `/luastop`.
- The console editor, panes, key setting, colouring, drawing rectangles off the edge; key ups
  reaching the game; the overlay copy.
- The script helpers against a fake host that records native calls and chat lines: the player
  helpers call the natives the trainer uses for the same thing, `chat` waits in a body and queues
  in handlers, timers follow a simulated clock, `on_key` fires once per press and not for keys the
  console took, `on_stop` runs once whatever ends a script, `json` round trips and refuses bad
  input, `vec3` reaches natives as a vector, the 1.1 `nearby` table matches the host.
- docs/LUA-API.md has a heading for every global and table function (`every_global_is_documented`).
- Every example in scripts/examples runs for 80 simulated frames (moving, driving, low health, a
  waypoint, its keys pressed), yields, stops cleanly at `/luastop`, writes no error and sends no
  save, mission skip, delete or `force` command.

Not tested in the game yet (needs a live check):

- Natives through the host on the real script thread, `devcmd` and `teleport` replies, autorun
  at load, hot reload. The helpers in game: the native hashes are the trainer's own, but
  their answers (health, speed, the vehicle) and `nearby` have not been read live from Lua; script
  keys through the real keyboard hook; the example scripts in game.
- The console window: drawing, fonts, typing on the real keyboard hook, F4 against the map's F2.
- How long a frame may take before the game stutters: the 100 ms and 200 ms limits are guesses.

How to check it live: press F4, type `return native(0x6471F11FF69D8A77)` in the editor and press
F5 (the player ped handle should show), run `while true do end` (the output should say "ended"
within a moment and the game keeps running), run `io.open('../x.txt', 'w')` (a sandbox error),
then `/luastop`. Lines starting with `lua:` in `worldsmith.log` show what ran.

## Plugin API

`src/ws_api.rs` holds the worldsmith plugin ABI (copied from worldsmith `core/src/plugin.rs`,
1.0 part) and a small safe wrapper. A plugin exports
`worldsmith_plugin_init(api: *const Api) -> *const PluginInfo`, checks the host's version,
registers its callbacks and returns its info. Every callback catches its own panics (see `guard`
in `src/lib.rs`), and `shutdown` joins the plugin's worker thread.

## Credits and licence

GPL-3.0-or-later (see LICENSE). The Lua runtime, the console and the Altify theme are ported from
worldsmith by worldsmithh and the worldsmith contributors (lua.rs, luaconsole.rs, brand.rs); that
credit must stay in every copy. Lua 5.4 via mlua (MIT).
