# Altify Lua Executor

A plugin for **worldsmith-expanded** that runs Lua 5.4 scripts inside the game and adds an
in-game Lua console. Scripts can call game natives, wait between frames, run worldsmith chat and
dev commands, and teleport the player. Single player, local only.

## Requirements

- worldsmith-expanded with the plugin API (plugin ABI 1.x). Older worldsmith builds do not load
  plugins.

## Install

1. Download `altify_lua.dll` from the Releases or Actions page, or build it (below).
2. Put it in `mods\worldsmith\plugins\` (create the folder if it is missing).
3. Start the game. Menu > Plugins lists "Altify Lua Executor" with its version when it loaded.

Remove the DLL to uninstall. Your scripts stay in `mods\worldsmith\scripts\`.

## Keys

- **F4** opens and closes the Lua console (Esc closes it too). `/luakey` moves it to the next F key
  the worldsmith menu and other plugins (the map's F2) do not use, `/luakey off` turns it off. It
  is saved in `mods\worldsmith\plugins\altify_lua.settings.txt` as `key=0x73`.
- In the console: Ctrl+Enter or F5 runs the editor, Ctrl+R runs the selected file, Ctrl+S saves,
  Ctrl+O loads, Ctrl+. stops every script, Ctrl+L clears the output, Ctrl+Tab or Tab switches pane.

## Features

- Chat and dev commands: `/lua <code>`, `/luarun <file>`, `/luastop`, `/luaconsole`, `/luakey`.
  Without the plugin, worldsmith's Teleport > Lua console row and these commands say which DLL to
  install.
- Scripts in `mods\worldsmith\scripts\*.lua`; everything in `scripts\autorun\` runs once at load.
- A file with `-- @hotreload` in its first five lines runs again whenever it is saved.
- Lua API: `native(hash, ...)`, `log(...)`, `wait(ms)`, `player()`, `ped_coords(ped)`,
  `teleport(x, y, z)`, `devcmd(text)`, `joaat(name)`, `v3(x, y, z)`, `asfloat(n)`,
  `on_tick(fn)`, `stop()`.
- Safety: an instruction budget per frame ends endless loops, errors end only their own script,
  `os.exit` is removed, and all script code runs on the game script thread.

Example:

```lua
-- @hotreload
local x, y, z = ped_coords()
log("I am at", x, y, z)
wait(1000)
teleport(x, y, z + 50)
```

## Build

```
cargo test
cargo build --release
```

The DLL is `target\release\altify_lua.dll`. Windows x64, Rust stable (edition 2024).

## Plugin API

`src/ws_api.rs` holds the worldsmith plugin ABI (copied from worldsmith `core/src/plugin.rs`) and a
small safe wrapper. A plugin exports `worldsmith_plugin_init(api: *const Api) -> *const PluginInfo`,
checks the host's version, registers its callbacks and returns its info. Every callback must catch
its own panics (see `guard` in `src/lib.rs`), and `shutdown` must join any thread the plugin started.

## Credits and licence

GPL-3.0-or-later (see LICENSE). The Lua runtime, the console and the Altify theme are ported from **worldsmith by
worldsmithh** and the worldsmith contributors (lua.rs, luaconsole.rs, brand.rs); that credit must stay in
every copy. Lua 5.4 via mlua (MIT).
