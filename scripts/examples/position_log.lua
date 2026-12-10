-- position_log.lua
-- What it does: writes your position every 5 seconds to scripts\position_log.json (the last
--   100 points), for example to retrace a route later. The file is rewritten when it stops.
-- How to run: /luarun examples/position_log
-- How to stop: /luastop, or Ctrl+. in the console (the file is written then).

local FILE = "position_log.json"
local KEEP = 100
local points = {}

local function write()
    local f = io.open(FILE, "w")
    if not f then return end
    f:write(json.encode(points))
    f:close()
end

on_stop(function()
    write()
    log("position_log: " .. #points .. " points in " .. FILE)
end)

every(5000, function()
    local p = player.pos()
    if not p then return end
    points[#points + 1] = {x = p.x, y = p.y, z = p.z, t = os.time()}
    if #points > KEEP then table.remove(points, 1) end
    if #points % 10 == 0 then write() end
end)

log("position_log: on")
