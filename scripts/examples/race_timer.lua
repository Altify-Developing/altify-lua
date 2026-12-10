-- race_timer.lua
-- What it does: a stopwatch between two points you save. F7 saves the start, F8 the finish.
--   The clock starts when you leave the start (10 m) and stops when you reach the finish.
--   Each time is written to the log with the best so far.
-- How to run: /luarun examples/race_timer, drive to the start and press F7, to the finish and
--   press F8, then go back to the start and race.
-- How to stop: /luastop, or Ctrl+. in the console.

local RADIUS = 10
local start, finish
local t0, best
local at_start = false

on_key("F7", function()
    start = player.pos()
    if start then log("race_timer: start saved at", start) end
end)

on_key("F8", function()
    finish = player.pos()
    if finish then log("race_timer: finish saved at", finish) end
end)

on_tick(function()
    if not (start and finish) then return end
    local p = player.pos()
    if not p then return end
    local in_start = p:dist(start) < RADIUS
    if at_start and not in_start then
        t0 = now()
        log("race_timer: go!")
    end
    at_start = in_start
    if t0 and p:dist(finish) < RADIUS then
        local secs = (now() - t0) / 1000
        t0 = nil
        if not best or secs < best then best = secs end
        log(string.format("race_timer: %.2f s (best %.2f s)", secs, best))
    end
end)

log("race_timer: F7 saves the start, F8 the finish")
