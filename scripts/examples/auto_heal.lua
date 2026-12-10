-- auto_heal.lua
-- What it does: checks your health twice a second and runs the trainer's /heal when it falls
--   below 40 percent, at most once every 5 seconds.
-- How to run: /luarun examples/auto_heal
-- How to stop: /luastop, or Ctrl+. in the console.

local LOW = 0.40
local PAUSE_MS = 5000
local last = -PAUSE_MS

every(500, function()
    local hp, max = player.health()
    if not hp or not max or max <= 0 then return end
    if hp / max < LOW and now() - last >= PAUSE_MS then
        last = now()
        log(string.format("auto_heal: health %d of %d, healing", hp, max))
        chat("heal")
    end
end)

log("auto_heal: on, below " .. math.floor(LOW * 100) .. " percent you are healed")
