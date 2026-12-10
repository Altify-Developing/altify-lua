-- template.lua
-- What it does: shows the shape of a script: settings at the top, setup, handlers, a main
--   loop with wait(), and cleanup in on_stop. It logs where you are every 10 seconds.
-- How to run: /luarun examples/template (with this folder in mods\worldsmith\scripts\examples).
-- How to stop: /luastop, Ctrl+. in the console, or press F11 (the script stops itself).

-- 1. Settings: what a user may want to change.
local EVERY_MS = 10000
local STOP_KEY = "F11"

-- 2. State: locals, so two scripts do not overwrite each other's globals.
local started = now()
local lines = 0

-- 3. Cleanup: runs once however the script ends. Undo here what the script turned on.
on_stop(function()
    log(string.format("template: stopped after %.0f s, %d lines", (now() - started) / 1000, lines))
end)

-- 4. Handlers: keys and timers. They cannot wait(); chat() in them is queued.
on_key(STOP_KEY, function()
    log("template: " .. STOP_KEY .. " pressed")
    stop()
end)

-- 5. The main loop: wait() gives the frame back to the game. Without it the limits end the script.
log("template: running, " .. STOP_KEY .. " stops it")
while true do
    local p = player.pos()
    if p then
        lines = lines + 1
        log("template: at", p)
    end
    wait(EVERY_MS)
end
