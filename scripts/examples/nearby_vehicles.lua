-- nearby_vehicles.lua
-- What it does: every 2 seconds counts the vehicles within 100 m and writes the count when it
--   changes, with the nearest one's distance.
-- How to run: /luarun examples/nearby_vehicles
-- How to stop: /luastop, or Ctrl+. in the console.

local RADIUS = 100
local last

while true do
    local list = nearby.vehicles(RADIUS)
    if #list ~= last then
        last = #list
        if #list > 0 then
            log(string.format("nearby_vehicles: %d within %d m, nearest %.0f m", #list, RADIUS, list[1].dist))
        else
            log(string.format("nearby_vehicles: none within %d m", RADIUS))
        end
    end
    wait(2000)
end
