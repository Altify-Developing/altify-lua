-- menu.lua
-- What it does: a small menu in the log and chat: the number keys of the number pad run trainer
--   commands. NUMPAD0 shows the menu again, NUMPAD9 closes it.
-- How to run: /luarun examples/menu (Num Lock on).
-- How to stop: NUMPAD9, /luastop, or Ctrl+. in the console.

local items = {
    {key = "NUMPAD1", label = "heal", line = "heal"},
    {key = "NUMPAD2", label = "armor", line = "armor"},
    {key = "NUMPAD3", label = "repair the car", line = "fix"},
    {key = "NUMPAD4", label = "teleport to the waypoint", line = "tp waypoint"},
    {key = "NUMPAD5", label = "sunny weather", line = "weather Sunny"},
}

local function show()
    log("menu:")
    for _, it in ipairs(items) do log("  " .. it.key .. "  " .. it.label) end
    log("  NUMPAD0  show this menu   NUMPAD9  close")
end

for _, it in ipairs(items) do
    on_key(it.key, function()
        chat(it.line, function(reply) log("menu: " .. it.label .. ": " .. reply) end)
    end)
end
on_key("NUMPAD0", show)
on_key("NUMPAD9", function() log("menu: closed") stop() end)

show()
