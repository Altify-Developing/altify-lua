-- speedometer.lua
-- What it does: while you drive, writes your speed in km/h and mph to the log once a second.
--   On foot it stays quiet.
-- How to run: /luarun examples/speedometer, then get in a vehicle.
-- How to stop: /luastop, or Ctrl+. in the console.

local EVERY_MS = 1000
local was_driving = false

every(EVERY_MS, function()
    local driving = player.in_vehicle()
    if driving then
        local mps = player.speed() or 0
        log(string.format("speed: %3.0f km/h  %3.0f mph", mps * 3.6, mps * 2.237))
    elseif was_driving then
        log("speed: on foot")
    end
    was_driving = driving
end)

log("speedometer: on, the speed shows while you drive")
