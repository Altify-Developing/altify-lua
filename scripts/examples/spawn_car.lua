-- spawn_car.lua
-- What it does: spawns one car in front of you by model name with the trainer's /car command,
--   and writes the trainer's answer. Change MODEL below (any name /car takes).
-- How to run: /luarun examples/spawn_car
-- How to stop: it ends by itself after the car is spawned. /luastop also stops it.

local MODEL = "sultan"

if player.in_vehicle() then
    log("spawn_car: you are in a vehicle; the car is spawned in front of you anyway")
end
local reply = chat("car " .. MODEL)
log("spawn_car:", reply)
