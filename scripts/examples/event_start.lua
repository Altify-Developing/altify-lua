-- event_start.lua
-- What it does: starts one of the game's random events with the trainer's /event start, then
--   writes which event scripts run every 10 seconds for a minute. Change EVENT below
--   (/event list shows the names). The trainer may teleport you to the event (/event back
--   returns you) and blocks game saves while it runs. It refuses during a mission.
-- How to run: /luarun examples/event_start (in free roam, not in a mission).
-- How to stop: it stops reporting after a minute. /event stop ends the event itself.

local EVENT = "yard sale"
local REPORTS = 6

log("event_start:", chat("event start " .. EVENT))
for i = 1, REPORTS do
    wait(10000)
    log(string.format("event_start: %d/%d %s", i, REPORTS, chat("event running") or ""))
end
log("event_start: done reporting; /event stop ends the event, /event back takes you back")
