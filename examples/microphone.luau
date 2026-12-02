-- The microphone is opened only while recording, and closed after: the indicator
-- is on exactly as long as something listens.
on("toggle", function()
    if fact.recording then
        local path, seconds = microphone.close()       -- the recording is saved first
        fact.recording = false
        text.said = string.format("saved %.1f s: %s", seconds or 0, path or "?")
    else
        microphone.open()                              -- the default input, 16 kHz, one channel
        microphone.record("note.wav")
        fact.recording = true
        text.said = "recording…"
    end
end)

-- How it goes, at most 20 times a second: never a call per sample.
on("microphone", function(e)
    if e.state == "error" then
        text.said = "error: " .. e.error
        fact.recording = false
    elseif e.recording then
        text.said = string.format("recording… %.1f s", e.seconds)
    end
end)
