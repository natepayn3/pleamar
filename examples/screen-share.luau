-- The first monitor, at most 15 copies a second. `sys.ask("screen.outputs")`
-- lists them: { { name, width, height }, … }.
local outputs = sys.ask("screen.outputs")
for _, o in ipairs(outputs) do
    log(o.name .. " · " .. o.width .. "×" .. o.height)
end

stream.open("desk", { screen = { output = outputs[1] and outputs[1].name, fps = 15 } })

on("stream:desk", function(e)
    if e.state == "error" then
        text.state = "error: " .. e.error
    else
        text.state = e.state
    end
end)
