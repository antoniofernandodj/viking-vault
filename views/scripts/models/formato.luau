--!strict
-- Como números viram texto na tela. Puro: sem `ctx`, sem `cofre`.

local formato = {}

function formato.tamanho(bytes: number): string
    local valor, unidade = bytes, "B"
    for _, proxima in { "KiB", "MiB", "GiB", "TiB" } do
        if valor < 1024 then
            break
        end
        valor /= 1024
        unidade = proxima
    end
    if unidade == "B" then
        return `{bytes} B`
    end
    local numero = string.gsub(string.format("%.1f", valor), "%.", ",")
    return `{numero} {unidade}`
end

-- `AAAA-MM-DD`, em UTC.
function formato.data(segundos: number): string
    return os.date("!%Y-%m-%d", segundos) :: string
end

return formato
