-- pleamar#179: what the logic hears of Return while the field has the keys.
on("key_down", function(name)
    if name == "Return" then fact.downs = fact.downs + 1 end
end)
on("key_up", function(name)
    if name == "Return" then fact.ups = fact.ups + 1 end
end)
on("submit:q", function(value)
    fact.submits = fact.submits + 1
    if held("Return") then fact.held = fact.held + 1 end
end)
