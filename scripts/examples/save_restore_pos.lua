-- save_restore_pos.lua
-- What it does: F9 saves where you stand, F10 takes you back there. The spot is kept in
--   scripts\saved_position.json, so it is still there next time. It never touches game saves.
-- How to run: /luarun examples/save_restore_pos
-- How to stop: /luastop, or Ctrl+. in the console.

local FILE = "saved_position.json"

local function load_spot()
    local f = io.open(FILE, "r")
    if not f then return nil end
    local ok, t = pcall(json.decode, f:read("a"))
    f:close()
    if ok and type(t) == "table" and t.x then return vec3(t.x, t.y, t.z) end
    return nil
end

local spot = load_spot()

on_key("F9", function()
    local p = player.pos()
    if not p then return end
    local f = assert(io.open(FILE, "w"))
    f:write(json.encode({x = p.x, y = p.y, z = p.z}))
    f:close()
    spot = p
    log("save_restore_pos: saved", p)
end)

on_key("F10", function()
    if not spot then
        log("save_restore_pos: nothing saved yet, press F9 first")
        return
    end
    teleport(spot)
    log("save_restore_pos: back to", spot)
end)

log("save_restore_pos: F9 saves the spot, F10 goes back" .. (spot and (" (saved: " .. tostring(spot) .. ")") or ""))
