--!strict
--!nolint FunctionUnused
-- O comportamento da tela. O que toca no cofre passa pela global `cofre`.

local formato = require("models/formato")

local RAIZ = 0
local INATIVIDADE = 5 * 60 -- segundos
local DUPLO_CLIQUE = 0.45
local LIMITE_BUSCA = 500
-- Larguras iniciais: árvore, lista (o que sobrar) e visualização. Os tetos
-- estão no `splitter` do `.gv`.
local PAINEIS = "230 fill 420"
local ZOOM_PASSO, ZOOM_MIN, ZOOM_MAX = 1.25, 0.25, 8

local pasta = RAIZ
local selecionado: number? = nil
local recortado: number? = nil
local ultimo_clique: { id: number, quando: number }? = nil
local ultima_atividade = os.time()
local confirmando_exclusao = false
local escolhendo = false -- há um diálogo de arquivo aberto
local liberando = false

-- Painel da direita. O texto aberto fica cifrado em RAM, cortado em páginas
-- (`cofre.texto_*`); só a página visível vai para o campo.
local aberto_em: number? = nil -- o texto que está no campo
local pagina, paginas = 1, 1
local sujo = false -- a página visível mudou desde que foi guardada
local alterado = false -- o arquivo tem mudança não gravada
local imagem_de: number? = nil
local montando = false -- o campo está sendo trocado
local ao_esvaziar: (() -> ())? = nil
local zoom = 1 -- 1 = imagem ajustada ao painel
local paineis_antes = PAINEIS -- as larguras a restaurar ao sair da tela cheia

local function definir_zoom(valor: number)
    zoom = math.clamp(valor, ZOOM_MIN, ZOOM_MAX)
    ctx.zoom = tostring(zoom)
    ctx.zoom_rotulo = `{math.floor(zoom * 100 + 0.5)}%`
end

-- ── Estado da tela ───────────────────────────────────────────────────────────

local function lista_json(itens: { any }): string
    return json.encode(json.array(itens))
end

local function texto(chave: string): string
    return tostring((ctx :: any)[chave] or "")
end

local function esquecer_senhas()
    ctx.senha = ""
    ctx.confirmacao = ""
end

local function fechar_painel_senha()
    ctx.trocando = ""
    ctx.usar_chave = false
    ctx.contador = "0"
    esquecer_senhas()
end

local function limpar_editor()
    aberto_em, imagem_de, sujo, alterado = nil, nil, false, false
    definir_zoom(1)
    for _, chave in { "editor", "texto", "imagem", "editor_aviso", "editor_nome", "editor_info", "alterado", "varias", "pagina" } do
        (ctx :: any)[chave] = ""
    end
end

local function limpar_tela()
    pasta, selecionado, recortado, ultimo_clique = RAIZ, nil, nil, nil
    confirmando_exclusao = false
    fechar_painel_senha()
    limpar_editor()
    montando, ao_esvaziar = false, nil
    pagina, paginas = 1, 1
    for _, chave in { "aberto", "busca", "nome", "status", "erro", "recorte", "total", "linha_sel", "cofre_nome" } do
        (ctx :: any)[chave] = ""
    end
    ctx.arvore = "[]"
    ctx.linhas = "[]"
    ctx.trilha = "[]"
    -- Caminhos abertos na árvore: começa só com a raiz.
    ctx.abertos = tostring(RAIZ)
    ctx.pasta_sel = tostring(RAIZ)
    ctx.excluir_rotulo = "Excluir"
    ctx.cheia = ""
    ctx.paineis, paineis_antes = PAINEIS, PAINEIS
end

local function ramo(id: number, rotulo: string): any
    local filhos = {}
    for _, item in cofre.listar(id) do
        if item.pasta then
            table.insert(filhos, ramo(item.id, item.nome))
        end
    end
    return { id = tostring(id), label = rotulo, items = json.array(filhos) }
end

-- A treeview identifica o nó pelo caminho de ids a partir da raiz.
local function publicar_arvore()
    ctx.arvore = lista_json({ ramo(RAIZ, "/") })

    local cadeia = { pasta }
    while cadeia[1] ~= RAIZ do
        table.insert(cadeia, 1, cofre.pai(cadeia[1]))
    end
    local caminhos = {}
    for i, id in cadeia do
        caminhos[i] = if i == 1 then tostring(id) else `{caminhos[i - 1]}/{id}`
    end
    ctx.pasta_sel = caminhos[#caminhos]

    -- Abre os ancestrais da pasta atual, preservando o que já estava aberto.
    local abertos = string.split(string.gsub(texto("abertos"), "[; ]", ","), ",")
    for i = 1, #caminhos - 1 do
        if not table.find(abertos, caminhos[i]) then
            table.insert(abertos, caminhos[i])
        end
    end
    local limpos = {}
    for _, caminho in abertos do
        if caminho ~= "" then
            table.insert(limpos, caminho)
        end
    end
    ctx.abertos = table.concat(limpos, ",")
end

local function publicar_lista()
    local termo = string.match(texto("busca"), "^%s*(.-)%s*$") :: string
    local itens = if termo ~= "" then cofre.buscar(termo, LIMITE_BUSCA) else cofre.listar(pasta)
    local linhas = {}
    for _, item in itens do
        local nome = if termo ~= "" then cofre.caminho(item.id) else item.nome
        table.insert(linhas, {
            id = tostring(item.id),
            nome = nome,
            icone = if item.pasta then "views/icons/pasta.svg" else "views/icons/arquivo.svg",
            tamanho = if item.pasta then "—" else formato.tamanho(item.tamanho),
            bytes = item.tamanho,
            data = formato.data(item.modificado),
            modificado = item.modificado,
        })
    end
    ctx.linhas = lista_json(linhas)
    ctx.total = `{#linhas} itens`
end

local function publicar_trilha()
    local itens = {}
    local id = pasta
    while id ~= RAIZ do
        local item = cofre.item(id)
        table.insert(itens, 1, { id = tostring(id), nome = if item then item.nome else "?" })
        id = cofre.pai(id)
    end
    table.insert(itens, 1, { id = tostring(RAIZ), nome = "/" })
    ctx.trilha = lista_json(itens)
end

-- ── Editor ───────────────────────────────────────────────────────────────────

local function marcar(sim: boolean)
    alterado = sim
    ctx.alterado = if sim then "1" else ""
end

local function cabecalho(item: any)
    ctx.editor_nome = item.nome
    ctx.editor_info = `{formato.tamanho(item.tamanho)} · {formato.data(item.modificado)}`
end

local function pendente(id: number): boolean
    return table.find(cofre.texto_pendentes(), id) ~= nil
end

-- Monta o painel com o arquivo `id`: imagem ou a página atual do texto.
local function montar(id: number?)
    montando = false
    local item = if id then cofre.item(id) else nil
    if not item or item.pasta then
        return
    end
    cabecalho(item)
    local imagem, erro_imagem = cofre.imagem(item.id)
    if imagem then
        imagem_de = item.id
        ctx.imagem = imagem
        return
    end
    if erro_imagem then
        ctx.editor_aviso = erro_imagem
        return
    end
    local total, erro = cofre.texto_abrir(item.id)
    if not total then
        ctx.editor_aviso = erro or "não foi possível ler"
        return
    end
    paginas = total
    pagina = math.clamp(pagina, 1, paginas)
    aberto_em = item.id
    ctx.texto = cofre.texto_pagina(item.id, pagina) or ""
    ctx.editor = "1"
    ctx.varias = if paginas > 1 then "1" else ""
    ctx.pagina = `{pagina} / {paginas}`
    marcar(pendente(item.id))
end

-- Devolve a página visível para a memória cifrada.
local function guardar_pagina(): string?
    if not aberto_em or not sujo then
        return nil
    end
    local erro = cofre.texto_mudar(aberto_em, pagina, texto("texto"))
    if not erro then
        sujo = false
    end
    return erro
end

-- Tira o campo da tela sem deixar texto nem histórico de desfazer para trás:
-- primeiro esvazia, redesenha, e só então `seguir` é chamada.
local function esvaziar(seguir: () -> ())
    local id = aberto_em
    if not id then
        limpar_editor()
        seguir()
        return
    end
    local erro = guardar_pagina()
    if erro then
        ctx.erro = erro
        return
    end
    -- Sem mudança pendente, não há por que manter o texto na memória.
    if not pendente(id) then
        cofre.texto_fechar(id)
    end
    aberto_em = nil
    montando = true
    ao_esvaziar = seguir
    ctx.texto = ""
    cofre.depois("campo_vazio")
end

-- Mais um redesenho sem o campo antes de montar: é o que descarta o histórico.
local function remontar()
    limpar_editor()
    montando = true
    cofre.depois("montar_campo")
end

local function publicar_editor()
    if montando then
        return
    end
    local item = if selecionado then cofre.item(selecionado) else nil
    local alvo = if item and not item.pasta then item.id else nil
    if alvo and (alvo == aberto_em or alvo == imagem_de) then
        cabecalho(item)
        return
    end
    esvaziar(function()
        limpar_editor()
        pagina = 1
        if alvo then
            remontar()
        end
    end)
end

function campo_vazio(): ()
    if not ao_esvaziar then
        return
    end
    local seguir = ao_esvaziar
    ao_esvaziar = nil
    ctx.editor = ""
    montando = false
    if seguir then
        seguir()
    end
    cofre.limpar()
end

function montar_campo(): ()
    if montando and not ao_esvaziar and cofre.aberto() then
        montar(selecionado)
    end
end

-- Grava um texto. Só o cifrado vai ao disco.
local function gravar(id: number): string?
    local erro = cofre.texto_salvar(id)
    -- Fora da tela e já gravado: não precisa continuar na memória.
    if not erro and id ~= aberto_em then
        cofre.texto_fechar(id)
    end
    return erro
end

local function salvar_tudo(): string?
    local erro = guardar_pagina()
    if erro then
        return erro
    end
    for _, id in cofre.texto_pendentes() do
        erro = gravar(id)
        if erro then
            return erro
        end
    end
    marcar(false)
    return nil
end

local function ha_alteracoes(): boolean
    -- Textos de arquivos já excluídos não contam.
    for _, id in cofre.texto_pendentes() do
        if not cofre.item(id) then
            cofre.texto_fechar(id)
        end
    end
    return sujo or #cofre.texto_pendentes() > 0
end

-- Republica tudo a partir do cofre.
local function publicar()
    if not cofre.aberto() then
        return
    end
    if not cofre.item(pasta) then
        pasta = RAIZ
    end
    if selecionado and not cofre.item(selecionado) then
        selecionado = nil
    end
    local recorte = if recortado then cofre.item(recortado) else nil
    if not recorte then
        recortado = nil
    end

    publicar_arvore()
    publicar_lista()
    publicar_trilha()
    publicar_editor()
    ctx.linha_sel = if selecionado then tostring(selecionado) else ""
    ctx.recorte = if recorte then recorte.nome else ""
    ctx.excluir_rotulo = if confirmando_exclusao then "Confirmar exclusão" else "Excluir"
end

-- ── Guardas ──────────────────────────────────────────────────────────────────

-- Todo handler de clique começa aqui. `false` = ignore o clique.
local function livre(mantem_confirmacao: boolean?): boolean
    ultima_atividade = os.time()
    if cofre.ocupado() or escolhendo or montando then
        return false
    end
    if not mantem_confirmacao then
        confirmando_exclusao = false
        ctx.excluir_rotulo = "Excluir"
    end
    return true
end

-- Roda uma sequência de diálogos, ignorando outros cliques enquanto isso.
local function com_dialogo<T...>(escolher: () -> T...): T...
    escolhendo = true
    local resultado = { escolher() }
    escolhendo = false
    ultima_atividade = os.time()
    return table.unpack(resultado)
end

-- Depois de disparar uma operação demorada.
local function aguardar(status: string, erro: string?)
    if erro then
        ctx.erro = erro
        return
    end
    ctx.erro = ""
    ctx.ocupado = "1"
    ctx.status = status
end

local function ir_para(destino: number)
    pasta, selecionado = destino, nil
    ctx.busca = ""
    publicar()
end

local function entrar_no_selecionado()
    local item = if selecionado then cofre.item(selecionado) else nil
    if not item then
        return
    end
    if item.pasta then
        ir_para(item.id)
    elseif texto("busca") ~= "" then
        -- Num resultado de busca, vai até a pasta do arquivo.
        ir_para(cofre.pai(item.id))
        selecionado = item.id
        publicar()
    end
end

-- Operações que só mexem no índice.
local function aplicar(erro: string?)
    ctx.erro = erro or ""
    if not erro then
        ctx.nome = ""
    end
    publicar()
end

local function nome_digitado(): string
    return string.match(texto("nome"), "^%s*(.-)%s*$") :: string
end

local function confirmacao_confere(): boolean
    if texto("senha") ~= texto("confirmacao") then
        ctx.erro = "A confirmação não confere com a senha."
        return false
    end
    return true
end

local function pedir_chave_nova(): string?
    return save_file({
        title = "Onde salvar o arquivo-chave (de preferência num pendrive)",
        default_name = "meu.chave",
    })
end

-- ── Ciclo de vida ────────────────────────────────────────────────────────────

function init(): ()
    limpar_tela()
    ctx.ocupado = ""
    ctx.modo = "abrir"
    ctx.sem_protecao = if cofre.sem_swap() then "" else "1"
    ctx.ordem = ""
    every(15000, "tique")
end

function on_error(mensagem: string): ()
    escolhendo = false
    ctx.erro = `erro interno: {mensagem}`
end

-- Trancamento por inatividade. Com um diálogo aberto, tranca do mesmo jeito.
local function fechar_cofre()
    esvaziar(function()
        cofre.trancar()
        limpar_tela()
        cofre.limpar()
    end)
end

function tique(): ()
    if os.time() - ultima_atividade < INATIVIDADE or cofre.ocupado() or montando then
        return
    end
    -- Trancar sozinho não pode perder trabalho: salva (cifrado) antes.
    if cofre.aberto() and ha_alteracoes() then
        local erro = salvar_tudo()
        if erro then
            ctx.erro = erro
            return
        end
    end
    fechar_cofre()
end

-- Uma thread do `cofre` terminou.
function concluido(): ()
    local resultado = cofre.resultado()
    if not resultado then
        return
    end
    ultima_atividade = os.time()
    ctx.ocupado = ""
    ctx.status = ""
    if not resultado.ok then
        ctx.erro = resultado.mensagem
    elseif resultado.mensagem ~= "" then
        local mensagem = if liberando
            then `Liberados {formato.tamanho(tonumber(resultado.mensagem) or 0)}.`
            else resultado.mensagem
        toast({ message = mensagem, kind = "success" })
    end
    liberando = false
    if cofre.aberto() then
        if texto("aberto") == "" then
            esquecer_senhas()
            ctx.aberto = "1"
            ctx.cofre_nome = cofre.nome() or ""
        end
        publicar()
    end
end

-- ── Entrada ──────────────────────────────────────────────────────────────────

function mudar_senha(valor: string): ()
    ultima_atividade = os.time()
    ctx.senha = valor
    ctx.contador = tostring(utf8.len(valor) or 0)
end

function mudar_confirmacao(valor: string): ()
    ultima_atividade = os.time()
    ctx.confirmacao = valor
end

function modo_abrir(): ()
    if livre() then
        ctx.modo = "abrir"
        ctx.erro = ""
        esquecer_senhas()
    end
end

function modo_criar(): ()
    if livre() then
        ctx.modo = "criar"
        ctx.erro = ""
        esquecer_senhas()
    end
end

function criar(): ()
    if not livre() or not confirmacao_confere() then
        return
    end
    local senha, usar_chave = texto("senha"), texto("usar_chave") == "true"
    local caminho, chave = com_dialogo(function(): (string?, string?)
        local destino = save_file({ title = "Onde criar o cofre", default_name = "meu.cofre" })
        if not destino or not usar_chave then
            return destino, nil
        end
        local arquivo_chave = pedir_chave_nova()
        if not arquivo_chave then
            return nil, nil
        end
        return destino, arquivo_chave
    end)
    if caminho then
        aguardar("Criando o cofre (derivando a chave)…", cofre.criar(caminho, senha, chave))
    end
end

function abrir(): ()
    if not livre() then
        return
    end
    local senha = texto("senha")
    if senha == "" then
        ctx.erro = "Digite a senha antes de escolher o cofre."
        return
    end
    ctx.erro = ""
    local caminho, chave = com_dialogo(function(): (string?, string?)
        local escolhido = open_file({ title = "Abrir cofre" })
        if not escolhido then
            return nil, nil
        end
        local precisa, erro = cofre.precisa_chave(escolhido)
        if erro then
            ctx.erro = erro
            return nil, nil
        end
        if not precisa then
            return escolhido, nil
        end
        local arquivo_chave = open_file({ title = "Arquivo-chave deste cofre" })
        if not arquivo_chave then
            return nil, nil
        end
        return escolhido, arquivo_chave
    end)
    if caminho then
        aguardar("Abrindo (derivando a chave)…", cofre.abrir(caminho, senha, chave))
    end
end

-- ── Explorador ───────────────────────────────────────────────────────────────

function trancar(): ()
    ultima_atividade = os.time()
    if cofre.ocupado() or montando then
        return
    end
    if cofre.aberto() and ha_alteracoes() then
        local descartar = confirm({
            title = "Descartar alterações?",
            message = "Há texto não salvo. Trancar agora descarta.",
            confirm_label = "Descartar e trancar",
            destructive = true,
        })
        if not descartar then
            return
        end
        sujo = false
    end
    fechar_cofre()
end

function ir_trilha(valor: string): ()
    local id = tonumber(valor)
    if livre() and id then
        ir_para(id)
    end
end

function editou(): ()
    ultima_atividade = os.time()
    if aberto_em and not montando then
        sujo = true
        marcar(true)
    end
end

function salvar(): ()
    local id = aberto_em
    if not livre() or not id or not alterado then
        return
    end
    local erro = guardar_pagina() or gravar(id)
    ctx.erro = erro or ""
    if not erro then
        marcar(false)
        publicar()
    end
end

function descartar(): ()
    local id = aberto_em
    if not livre() or not id then
        return
    end
    sujo = false
    esvaziar(function()
        cofre.texto_fechar(id)
        remontar()
    end)
end

local function virar(passo: number)
    local destino = pagina + passo
    if not livre() or not aberto_em or destino < 1 or destino > paginas then
        return
    end
    esvaziar(function()
        pagina = destino
        remontar()
    end)
end

function pagina_anterior(): ()
    virar(-1)
end

function pagina_seguinte(): ()
    virar(1)
end

function novo_arquivo(): ()
    if not livre() then
        return
    end
    local id, erro = cofre.novo_arquivo(pasta, nome_digitado())
    if id then
        selecionado = id
    end
    aplicar(erro)
end

function escolher_pasta(caminho: string): ()
    local id = tonumber(string.match(caminho, "[^/]+$"))
    if livre() and id then
        ir_para(id)
    end
end

function selecionar(valor: string): ()
    local id = tonumber(valor)
    if not livre() or not id then
        return
    end
    local agora = os.clock()
    local duplo = ultimo_clique ~= nil and ultimo_clique.id == id and agora - ultimo_clique.quando < DUPLO_CLIQUE
    selecionado = id
    ultimo_clique = if duplo then nil else { id = id, quando = agora }
    -- Sempre republica: o editor nunca pode mostrar um arquivo que não é o
    -- selecionado.
    publicar()
    if duplo then
        entrar_no_selecionado()
    end
end

function entrar(): ()
    if livre() then
        entrar_no_selecionado()
    end
end

function subir(): ()
    if livre() then
        ir_para(cofre.pai(pasta))
    end
end

function mudar_busca(valor: string): ()
    ultima_atividade = os.time()
    if not cofre.ocupado() and not escolhendo then
        selecionado = nil
        ctx.busca = valor
        publicar()
    end
end

function mudar_nome(valor: string): ()
    ultima_atividade = os.time()
    ctx.nome = valor
end

function nova_pasta(): ()
    if livre() then
        aplicar(cofre.criar_pasta(pasta, nome_digitado()))
    end
end

function renomear(): ()
    if livre() and selecionado then
        aplicar(cofre.renomear(selecionado, nome_digitado()))
    end
end

function excluir(): ()
    if not livre(true) or not selecionado then
        return
    end
    if confirmando_exclusao then
        confirmando_exclusao = false
        local id = selecionado
        selecionado = nil
        if id == aberto_em then
            sujo = false
        end
        cofre.texto_fechar(id)
        aplicar(cofre.excluir(id))
    else
        confirmando_exclusao = true
        ctx.excluir_rotulo = "Confirmar exclusão"
    end
end

function recortar(): ()
    if livre() then
        recortado = selecionado
        publicar()
    end
end

function colar(): ()
    if not livre() or not recortado then
        return
    end
    local erro = cofre.mover(recortado, pasta)
    -- Se falhou, o recorte continua valendo para tentar em outra pasta.
    if not erro then
        recortado = nil
    end
    aplicar(erro)
end

function add_arquivos(): ()
    if not livre() then
        return
    end
    local destino = pasta
    local origens = com_dialogo(function()
        return open_files({ title = "Adicionar ao cofre" })
    end)
    if origens and cofre.aberto() then
        aguardar("Cifrando…", cofre.importar(destino, origens))
    end
end

function add_pastas(): ()
    if livre() then
        aguardar("Cifrando…", cofre.importar_pastas(pasta))
    end
end

function extrair(): ()
    if not livre() then
        return
    end
    local id = selecionado or pasta
    local destino = com_dialogo(function(): string?
        local aceito = confirm({
            title = "Gravar em claro no disco?",
            message = "Extrair grava o conteúdo descriptografado no disco, onde ele pode ser recuperado depois.",
            confirm_label = "Extrair assim mesmo",
            destructive = true,
        })
        if not aceito then
            return nil
        end
        return pick_folder({ title = "Extrair para" })
    end)
    -- Pode ter trancado por inatividade com o diálogo aberto.
    if destino and cofre.aberto() then
        aguardar("Decifrando…", cofre.extrair(id, destino))
    end
end

function compactar(): ()
    if livre() then
        liberando = true
        aguardar("Liberando espaço…", cofre.liberar_espaco())
    end
end

function painel_senha(): ()
    if not livre() then
        return
    end
    if texto("trocando") ~= "" then
        fechar_painel_senha()
        publicar()
    else
        -- O painel cobre o explorador: o editor sai da tela antes.
        esvaziar(function()
            limpar_editor()
            fechar_painel_senha()
            ctx.trocando = "1"
        end)
    end
end

function trocar_senha(): ()
    if not livre() or not confirmacao_confere() then
        return
    end
    local senha, usar_chave = texto("senha"), texto("usar_chave") == "true"
    -- A regra do tamanho é do Rust; aqui só evita abrir o diálogo à toa.
    if (utf8.len(senha) :: number) < 16 then
        ctx.erro = "A senha precisa de pelo menos 16 caracteres."
        return
    end
    -- Os campos já foram copiados: não ficam na tela durante a reescrita.
    fechar_painel_senha()
    local chave: string? = nil
    if usar_chave then
        chave = com_dialogo(pedir_chave_nova)
        if not chave then
            return
        end
    end
    if cofre.aberto() then
        aguardar("Cifrando tudo com a senha nova…", cofre.trocar_senha(senha, chave))
    end
end

-- ── Visualização ─────────────────────────────────────────────────────────────

-- A visualização toma a janela: os outros painéis saem do `splitter`.
function tela_cheia(): ()
    if not livre() then
        return
    end
    if texto("cheia") == "" then
        paineis_antes = texto("paineis")
        ctx.paineis = "fill"
        ctx.cheia = "1"
    else
        ctx.paineis = paineis_antes
        ctx.cheia = ""
    end
end

function sair_da_tela_cheia(): ()
    if texto("cheia") ~= "" then
        tela_cheia()
    end
end

function aumentar_zoom(): ()
    ultima_atividade = os.time()
    definir_zoom(zoom * ZOOM_PASSO)
end

function diminuir_zoom(): ()
    ultima_atividade = os.time()
    definir_zoom(zoom / ZOOM_PASSO)
end

-- Clique, clique secundário e `Ctrl` + rolagem na própria imagem.
function mudar_zoom(valor: number): ()
    ultima_atividade = os.time()
    if imagem_de then
        definir_zoom(tonumber(valor) or zoom)
    end
end

function ajustar_zoom(): ()
    ultima_atividade = os.time()
    definir_zoom(1)
end
