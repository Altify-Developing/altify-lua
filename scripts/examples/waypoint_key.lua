-- waypoint_key.lua
-- What it does: press F6 to teleport to the waypoint on the map (the trainer's /tp waypoint,
--   which finds the ground). Without a waypoint it says so and does nothing.
-- How to run: /luarun examples/waypoint_key, then set a waypoint and press F6.
-- How to stop: /luastop, or Ctrl+. in the console.

local KEY = "F6"

on_key(KEY, function()
    if not waypoint() then
        log("waypoint_key: set a waypoint on the map first")
        return
    end
    -- in a handler chat() is queued: the reply comes to the callback
    chat("tp waypoint", function(reply) log("waypoint_key:", reply) end)
end)

log("waypoint_key: press " .. KEY .. " to go to the waypoint")
