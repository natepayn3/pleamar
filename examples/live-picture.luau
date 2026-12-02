-- The feeder is a program of this folder; its output is the feed. With
-- `answers = true` it would also hear `seen N` on its input for each frame painted.
stream.open("demo", { spawn = { "python3", "live-feeder.py", "320", "180", "30" } })

-- Only changes of state arrive here, never a call per frame.
on("stream:demo", function(e)
    if e.state == "error" then
        text.state = "error: " .. e.error
    else
        text.state = e.state .. " · " .. e.width .. "×" .. e.height
    end
end)
