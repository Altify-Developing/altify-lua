-- weather_cycle.lua
-- What it does: asks the trainer for its weather list (/weather) and moves to the next weather
--   every 15 seconds. When it stops it gives the weather back to the game ("Game").
-- How to run: /luarun examples/weather_cycle
-- How to stop: /luastop, or Ctrl+. in the console (the game's weather comes back).

local EVERY_MS = 15000

-- "weather: Game, Sunny, Clear, ..." -> {"Sunny", "Clear", ...}
local function weathers()
    local reply = chat("weather") or ""
    local list = {}
    for name in (reply:match(":%s*(.*)") or ""):gmatch("[^,]+") do
        name = name:match("^%s*(.-)%s*$")
        if name ~= "" and name ~= "Game" then list[#list + 1] = name end
    end
    return list
end

local list = weathers()
if #list == 0 then
    log("weather_cycle: the trainer gave no weather list")
    return
end

on_stop(function() chat("weather Game") end)

local i = 0
while true do
    i = i % #list + 1
    log("weather_cycle:", chat("weather " .. list[i]))
    wait(EVERY_MS)
end
