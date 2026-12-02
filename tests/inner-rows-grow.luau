-- The first card has two options (within the rows made at first), the second seven (past them).
local function opts(n)
    local list = {}
    for i = 1, n do list[i] = { t = tostring(i) } end
    return list
end
model.cards = { { id = 1, opts = opts(2) }, { id = 2, opts = opts(7) } }
