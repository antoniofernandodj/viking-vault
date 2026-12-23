-- Tipos da global `cofre`, instalada por `src/api.rs`.
-- Nas operações, `nil` é sucesso e texto é o erro.

export type Item = { id: number, nome: string, pasta: boolean, tamanho: number, modificado: number }

declare cofre: {
    aberto: () -> boolean,
    ocupado: () -> boolean,
    -- demoradas: disparam a ação `concluido`
    criar: (caminho: string, senha: string, novaChave: string?) -> string?,
    abrir: (caminho: string, senha: string, chave: string?) -> string?,
    importar: (pasta: number, origens: { string }) -> string?,
    importar_pastas: (pasta: number) -> string?,
    extrair: (id: number, destino: string) -> string?,
    liberar_espaco: () -> string?,
    trocar_senha: (senha: string, novaChave: string?) -> string?,
    resultado: () -> { ok: boolean, mensagem: string }?,
    -- imediatas
    precisa_chave: (caminho: string) -> (boolean?, string?),
    trancar: () -> boolean,
    listar: (pasta: number) -> { Item },
    buscar: (termo: string, limite: number) -> { Item },
    item: (id: number) -> Item?,
    pai: (id: number) -> number,
    caminho: (id: number) -> string,
    previa: (id: number, limite: number) -> (string?, boolean),
    criar_pasta: (pai: number, nome: string) -> string?,
    renomear: (id: number, nome: string) -> string?,
    mover: (id: number, destino: number) -> string?,
    excluir: (id: number) -> string?,
    -- texto e imagem: o conteúdo nunca passa pelo disco em claro.
    -- As páginas contam a partir de 1.
    texto_abrir: (id: number) -> (number?, string?),
    texto_pagina: (id: number, pagina: number) -> string?,
    texto_mudar: (id: number, pagina: number, texto: string) -> string?,
    texto_salvar: (id: number) -> string?,
    texto_fechar: (id: number) -> (),
    texto_pendentes: () -> { number },
    imagem: (id: number) -> (string?, string?),
    novo_arquivo: (pai: number, nome: string) -> (number?, string?),
    nome: () -> string?,
    depois: (acao: string) -> (),
    limpar: () -> (),
    sem_swap: () -> boolean,
}
