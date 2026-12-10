# Altify Lua Executor: script API

Lua 5.4 scripts for the worldsmith trainer. This page lists every global the plugin adds, how
scripts are found and run, and the limits they run under. A unit test (`every_global_is_documented`
in `src/lua.rs`) fails when a global or table function of the plugin has no `### ` heading here.

Examples to copy from are in [`scripts/examples`](../scripts/examples).

## Running scripts

| Where | What |
| --- | --- |
| `mods\worldsmith\scripts\<name>.lua` | your scripts. `/luarun <name>` runs one (`/luarun examples/speedometer` for a file in a subfolder). |
| `mods\worldsmith\scripts\autorun\*.lua` | run once, in name order, when the plugin loads. |
| `-- @hotreload` in the first five lines | the file runs again (as a fresh run of the same script) each time it is saved, checked once a second. |

Chat and dev commands:

- `/lua <code>`: run a line of Lua. An expression shows its value (`/lua 1 + 2` answers `3`).
- `/luarun <file>`: run `scripts\<file>.lua`. Running a script that is already running ends the old
  run first (its `on_stop` handlers run).
- `/luastop`: end every script (their `on_stop` handlers run) and drop the Lua state. Globals are
  gone after it; the next run starts a fresh state and reads the `sandbox` setting again.
- `/luaconsole`: open or close the console. `/luakey [next|off|show]`: the console key.

Script files larger than 4 MiB are not run.

## Console keys

F4 opens the console (unless `/luakey` moved it). It opens only when the trainer menu, the chat
and other overlays (the map) are closed. While it is open it takes every key except Alt
combinations and the Windows keys, so a script's `on_key` does not fire while the console is open.

- Ctrl+Enter or F5: run the editor's text. Ctrl+R: run the file selected in the list. Ctrl+O: load
  it into the editor. Ctrl+S: save the editor to its file, or to a new `scratchN.lua`.
- Ctrl+. (period): stop every script, as `/luastop`. Ctrl+L: clear the output.
- Ctrl+Tab and Ctrl+Shift+Tab, Tab in the list or output: switch panes. Tab in the editor puts
  in four spaces. Ctrl+Page Up and Ctrl+Page Down scroll the output from any pane.
- Esc closes the console.

## How a script runs

A script is a coroutine on the game's script thread. Its own code (the file's body) runs until it
calls `wait`, `chat` or `devcmd`, which give the frame back; it continues on a later frame. A
script stays alive while its body can continue or while it has an `on_tick`, `every`, `after`,
`on_key` handler or a pending `chat` callback. When nothing is left it ends and its `on_stop`
handlers run once.

Handlers are called by the plugin, outside the script's body. They cannot wait: `wait` in a
handler is an error, and `chat` and `devcmd` in a handler queue the line and return `nil` at once
(pass a callback to get the reply).

### Errors

Any error (a Lua error, a refused native, a sandbox refusal, the limits) ends only the script it
happened in. The message goes to the console output, the chat and `worldsmith.log` as
`<script> error: <message>` or `<script> ended: <why>`. `on_stop` handlers still run. `pcall`
catches ordinary errors as usual, but not the limits below.

### Limits

- One resume of a script, and each handler call, may run 2,000,000 Lua instructions and 100 ms.
  Past either the script is ended ("ended: ran longer than 100 ms in one frame (add wait())").
  `pcall`, `xpcall`, `coroutine.resume` and `coroutine.wrap` pass this on instead of catching it.
- After 200 ms of Lua in one frame the remaining scripts wait for the next frame; a different
  script goes first each frame.
- The whole Lua state may hold 256 MiB; past that the allocating script gets a memory error.
- `setmetatable` refuses a metatable with `__gc` (finalizers run outside the limits).
- The limits are checked every 100 instructions. One C call that never returns (a pathological
  `string.find` pattern on a long string) is not interrupted.
- A native call takes at most 32 argument slots. At most 256 `chat` and `devcmd` lines may wait for
  the trainer at once, and a single run of code may make at most 1024 handlers.

### Sandbox

On by default:

- `io.open`, `io.lines`, `io.input`, `io.output`, `loadfile`, `dofile`, `os.remove`, `os.rename`
  and `require` reach files under `mods\worldsmith\scripts\` only. Paths are relative to that
  folder; `..`, drive letters, `\\server` paths, streams (`:`) and device names (`CON`, `NUL`,
  `COM1` ...) are refused with a `sandbox:` error. `require("lib.m")` loads `scripts\lib\m.lua`.
- Removed: `io.popen`, `io.tmpfile`, `io.read`, `os.execute`, `os.exit`, `os.getenv`,
  `os.tmpname`, `os.setlocale`, `package.loadlib`. The `debug` library is not loaded. `os.clock`,
  `os.time`, `os.date` and `os.difftime` stay.
- In every mode `load` and `loadfile` take source text only (no precompiled chunks), and `os.exit`
  is gone (it would close the game).

`sandbox=off` in `mods\worldsmith\plugins\altify_lua.settings.txt`, then `/luastop` or a restart,
gives the complete `io` and `os` (except `os.exit`) and any path.

`print` and `io.write` write to the console output, like `log`.

## Values

- A **handle** is a table of two integers, `{h0, h1}`, as the game's script handles take two
  argument slots. `player.ped()`, `player.vehicle()` and `nearby` return them; `native` takes them.
- A **vec3** is a table with `x`, `y`, `z` (see `vec3`). `native` passes it as a vector (two
  slots, like `v3`).
- Positions are in metres in the game's world coordinates, speeds in metres per second, times in
  milliseconds.

## Game

### `native(hash, ...)`

Calls a game native on the script thread. `hash` is an integer or a hex string. Arguments: `nil`
(0), booleans, integers, floats (sent as 32-bit floats), handles, vec3s, `v3(...)` pairs, and
strings `f1.5` (float), `i-3` / `123` / `0x10` (integer), `hname` (the joaat hash of `name`).
Returns up to four integers (the return slots); use `asfloat` for a float result.

```lua
local ped = native(0x6471F11FF69D8A77)            -- PLAYER_PED_ID: ped is an integer pair
```

Errors: a hash that is not a number, an argument that cannot be passed (a function, a table
nested three deep), more than 32 slots, or a native the host could not run (unknown hash, not
ready). The plugin cannot check how many arguments a native expects: a wrong count goes to the
game as given, so test new natives with care. Natives of GTA VI differ from GTA V; the hashes in
this document are the ones the trainer itself uses.

### `player()`

The player's ped handle (`{h0, h1}`), or `nil` when there is no game. Same as `player.ped()`.

### `player.ped()`

The player's ped handle, or `nil`.

```lua
local h = player.ped()
```

### `player.pos()`

The player's position as a vec3, or `nil`. Read from the trainer's memory read, with
`GET_ENTITY_COORDS` as a fallback, so it also works in a handler at any time.

```lua
local p = player.pos() log("at", p)
```

### `player.vehicle()`

The handle of the vehicle the player is in (or entering), or `nil` on foot
(`GET_VEHICLE_PED_IS_USING`).

```lua
if player.vehicle() then log("driving") end
```

### `player.in_vehicle()`

`true` when `player.vehicle()` is not `nil`.

### `player.health()`

Two integers: the player's health and maximum health (`GET_ENTITY_HEALTH`, `GET_PED_MAX_HEALTH`),
or `nil`.

```lua
local hp, max = player.health()
```

### `player.speed()`

The speed in m/s of the player's vehicle, or of the player on foot (`GET_ENTITY_SPEED`), or `nil`.

```lua
log(string.format("%.0f km/h", player.speed() * 3.6))
```

### `waypoint()`

The map waypoint as a vec3, or `nil` when none is set. Its `z` is what the game reports for the
waypoint (often not the ground height); `chat("tp waypoint")` finds the ground for you.

```lua
local w = waypoint() if w then log("waypoint", w) end
```

### `nearby`

A table with `nearby.peds` and `nearby.vehicles`. Needs a worldsmith core with plugin API 1.1 or
newer (every current core); an older one gives the error "this worldsmith core is older than plugin
API 1.1".

### `nearby.vehicles(radius, max, at)`

Vehicles within `radius` metres (default 100, at most 2000) of `at` (a vec3, default the player),
nearest first, at most `max` (default 64, at most 256). Each entry: `{handle = {h0, h1}, model =
<integer>, pos = <vec3>, dist = <metres>}`. Returns an empty list when the player position is not
known.

```lua
log(#nearby.vehicles(50), "vehicles within 50 m")
```

### `nearby.peds(radius, max, at)`

People within `radius` metres, the player left out, as `nearby.vehicles`.

### `ped_coords(ped)`

Three numbers x, y, z of a ped (a handle; the player when left out), or nothing without a game.

```lua
local x, y, z = ped_coords()
```

### `teleport(x, y, z)`

Teleports the player through the trainer's `tp x y z` dev command and returns its reply. Takes a
vec3 too. Like `devcmd`, it waits in a script's own code and is queued in a handler.

```lua
teleport(vec3(100, 200, 40))
```

## Trainer commands

### `chat(line, callback)`

Runs a trainer chat command (any command from CHAT-COMMANDS.md, the slash optional) on the
trainer's worker thread. In a script's own code without a callback it waits for the command and
returns its reply text. In a handler, or with a callback, it queues the line and returns `nil`; the
callback gets the reply on a later frame (it runs as a handler of the script).

```lua
local reply = chat("/weather")              -- "weather: Game, Sunny, ..."
chat("heal", function(r) log(r) end)
```

Errors: a callback that is not a function, more than 256 lines waiting. A command the trainer
does not know answers `unknown command` (that is a reply, not an error). Commands that refuse in a
mission (`/event start`, `/rob`, `/dv`) refuse here too.

### `devcmd(line, callback)`

Runs a dev command line (the lines `devcmd.txt` takes: `tp x y z`, `mark <text>`, `event ...`).
Waits and returns the reply in a script's own code; queues it in a handler, as `chat`.

```lua
devcmd("mark lap start")
```

## Output

### `log(...)`

Writes its arguments, turned to text and joined with spaces, as one line in the console output,
the chat box and `worldsmith.log` (lines starting with `lua:`). `print` and `io.write` do the same.

```lua
log("health", player.health())
```

## Time and waiting

### `wait(ms)`

Gives the frame back and continues after at least `ms` milliseconds (0: the next frame). Only in
a script's own code; in a handler it is an error. A long loop needs a `wait` in it, or the limits
end it.

```lua
while true do log(player.pos()) wait(1000) end
```

### `sleep(ms)`

The same as `wait`.

### `now()`

Milliseconds since the plugin loaded, as a number with a fraction. For timing (`os.clock` is the
CPU time of the game process, not wall time).

```lua
local t0 = now() wait(500) log(now() - t0)
```

## Handlers and timers

### `on_tick(fn)`

Calls `fn()` every frame until the script ends, `stop()` is called, or `cancel(id)`. Returns the
handler's id. Each call is limited like a resume. An error ends the script.

```lua
on_tick(function() if player.in_vehicle() then log("in a car") stop() end end)
```

### `every(ms, fn)`

Calls `fn()` every `ms` milliseconds (checked each frame, so never more often than once a frame).
Returns an id for `cancel`.

```lua
local id = every(1000, function() log(player.pos()) end)
```

### `after(ms, fn)`

Calls `fn()` once, `ms` milliseconds from now. Returns an id for `cancel`.

```lua
after(5000, function() log("five seconds later") end)
```

### `on_key(key, fn)`

Calls `fn()` each time `key` goes down (once per press, no auto repeat). `key` is a name: `F1` to
`F24`, `A` to `Z`, `0` to `9`, `NUMPAD0` to `NUMPAD9`, `SPACE`, `ENTER`, `TAB`, `BACKSPACE`,
`INSERT`, `DELETE`, `HOME`, `END`, `PAGEUP`, `PAGEDOWN`, `UP`, `DOWN`, `LEFT`, `RIGHT`, `MULTIPLY`,
`ADD`, `SUBTRACT`, `DECIMAL`, `DIVIDE` (any case), or a Windows virtual key code. Returns an id
for `cancel`.

The key still reaches the game and the trainer: pick one they do not use (F4 is the console, F2
the map, the trainer menu has its own). Keys are not seen while the trainer menu, the chat, the
console or another overlay is open. Errors: a name that is not a key.

```lua
on_key("F6", function() chat("tp waypoint") end)
```

### `on_stop(fn)`

Calls `fn()` once when the script ends, whatever ends it: the body finishing, `stop()`, an error,
the limits, `/luastop`, or running the script again. Use it to undo what the script turned on.
In it `wait` is an error, `chat` and `devcmd` are queued (the reply is not delivered: the script is
gone), and new handlers are ignored. Not called when the game or the trainer unloads.

```lua
on_stop(function() log("bye") end)
```

### `cancel(id)`

Removes the handler with that id (from `on_tick`, `every`, `after`, `on_key` or `on_stop`).
Returns `true` for an id that was handed out, `false` otherwise. A script whose last handler is
cancelled, and whose body has finished, ends.

```lua
local t = every(100, tick) after(2000, function() cancel(t) end)
```

### `stop()`

Ends the script that calls it, from its body or from any of its handlers. Its `on_stop` handlers
run. The output shows nothing for it except `worldsmith.log`.

```lua
if not player.ped() then stop() end
```

## Helpers

### `joaat(name)`

The game's name hash of `name` (Jenkins one at a time, lower case), as an integer.

```lua
local h = joaat("adder")
```

### `v3(x, y, z)`

A vector for `native` as the two-slot pair the game takes, `{a, b}`.

```lua
native(hash, player.ped(), v3(0, 0, 100))   -- a native that takes an entity and a vector
```

### `unv3(a, b)`

The reverse of `v3`: three numbers from two return slots of a native.

```lua
local x, y, z = unv3(native(0x6C660BB25792A0F9, player.ped(), 0))
```

### `asfloat(n)`

The 32-bit float in the low half of an integer return slot.

```lua
local speed = asfloat(native(0x5ACC207E04945AEF, player.ped()))
```

### `vec3(x, y, z)`

A point or direction with fields `x`, `y`, `z`. Also `vec3({x, y, z})` and `vec3(other)`.
Supports `a + b`, `a - b`, `a * 2`, `2 * a`, `-a`, `a == b` and `tostring(a)` ("(1.00, 2.00,
3.00)"). `native` and `teleport` take one directly.

```lua
local ahead = player.pos() + vec3(0, 10, 0)
```

### `vec3:len()`

The length.

### `vec3:dist(other)`

The distance to another vec3.

```lua
if player.pos():dist(home) < 5 then log("home") end
```

### `vec3:dist2d(other)`

The distance on the map, height left out.

### `vec3:unpack()`

`x, y, z` as three numbers.

### `json`

A table with `json.encode` and `json.decode`, for saving data in files under the scripts folder.

### `json.encode(value)`

Text in JSON. A table whose keys are exactly 1 to n is an array (an empty table is `[]`); any
other table is an object with its keys sorted (string keys, numbers written as strings). Errors:
functions, NaN or infinity, keys of other types, tables nested deeper than 64 (a table that holds
itself), or more than 16 MiB of text.

```lua
local text = json.encode({pos = player.pos(), when = os.time()})
```

### `json.decode(text)`

The Lua value for a JSON text. `null` becomes `nil` (so an array with `null` in it has a hole).
Integers stay integers. Errors name the byte where the text went wrong.

```lua
local t = json.decode('{"a": [1, 2]}')
```

## Files

Use `io.open` with a name relative to the scripts folder:

```lua
local f = assert(io.open("positions.json", "w")) f:write(json.encode(p)) f:close()
```

With the sandbox on, the scripts folder is the only place a script can read or write.

## What a script cannot do

- Wait inside a handler, or inside a coroutine of its own (a `wait`, `chat` or `devcmd` there
  yields to that coroutine, not to the plugin).
- Draw on screen. There is no HUD or text drawing call: output goes to the console, the chat box
  and the log.
- Block a key from the game: `on_key` only watches.
- Read the game's own state the trainer does not expose: there is no list of natives with their
  arguments, and no event that fires on game events (death, mission start). Poll with `every`.
- Spawn people or vehicles of its own. Use the trainer's commands (`chat("car sultan")`); the
  vehicles they spawn belong to the trainer.
- Survive `/luastop`, a core reload or the game closing: nothing is kept but files.
- Run on another player's game. Scripts are local, single player.
