-- follow_me.lua
-- What it does: keeps a companion with you. Each time you have moved 25 m it runs the trainer's
--   /bring, which brings the selected person (or the nearest within 30 m) to you. Select someone
--   in the trainer first, or stand next to them when you start it.
-- How to run: /luarun examples/follow_me
-- How to stop: /luastop, or Ctrl+. in the console.

local STEP = 25
local last = player.pos()

every(1000, function()
    local p = player.pos()
    if not p then return end
    if not last then last = p return end
    if p:dist(last) >= STEP then
        last = p
        chat("bring", function(reply) log("follow_me:", reply) end)
    end
end)

log("follow_me: on, your companion is brought along every " .. STEP .. " m")
