--!strict
local formato = require("models/formato")

function test_tamanho()
    assert_eq(formato.tamanho(0), "0 B")
    assert_eq(formato.tamanho(512), "512 B")
    assert_eq(formato.tamanho(1536), "1,5 KiB")
    assert_eq(formato.tamanho(3 * 1024 * 1024 * 1024), "3,0 GiB")
end

function test_data_em_utc()
    assert_eq(formato.data(0), "1970-01-01")
    assert_eq(formato.data(1709164800), "2024-02-29")
end
