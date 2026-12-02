-- The first camera there is, at 1280×720 or the nearest it gives. Its frames
-- never pass through here: only its changes of state do.
local cameras = sys.ask("camera.devices")
for _, c in ipairs(cameras) do
    log(c.id .. " · " .. c.name .. " · " .. table.concat(c.formats, ", "))
end

if #cameras == 0 then
    text.state = "no camera"
else
    stream.open("cam", { camera = { device = cameras[1].id, width = 1280, height = 720, fps = 30 } })
end

on("stream:cam", function(e)
    if e.state == "error" then
        text.state = "error: " .. e.error
    else
        text.state = e.state
    end
end)
