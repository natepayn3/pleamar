local words = { "una", "respuesta", "que", "crece", "mientras", "el", "agente", "escribe", "otra", "línea" }
local n = 0
model.said = { { id = 1, text = "hola" } }
after(150, function() model.said = { { id = 1, text = "hola" }, { id = 2, text = "una respuesta nueva, ya de dos líneas en cuanto llega a la burbuja" } } end)
every(90, function()
    n = n + 1
    if n < 3 or n > 20 then return end
    local t = ""
    for i = 1, n * 3 do t = t .. words[(i % #words) + 1] .. " " end
    model.said = { { id = 1, text = "hola" }, { id = 2, text = t } }
end)
