# cofre

Um arquivo único que guarda uma árvore de pastas inteira, cifrada, com
navegador gráfico feito em [glacier-ui](https://github.com/antoniofernandodj/glacier-ui).

```sh
cargo run --release
```

## Proteção

- XChaCha20-Poly1305 com chave mestra aleatória de 256 bits.
- Senha derivada com Argon2id (1 GiB, 4 passagens): alguns segundos por tentativa.
- Arquivo-chave opcional: sem ele, nem a senha certa abre.
- O cabeçalho tem duas cópias; uma estragada é refeita na abertura.
- Trocar a senha troca também a chave mestra e cifra tudo de novo.
- Nomes, pastas e tamanhos individuais ficam dentro do índice cifrado.

A força bruta contra a chave de 256 bits é inviável. O que um atacante pode
tentar é **adivinhar a senha**: use uma frase de 6 ou mais palavras sorteadas,
ou o arquivo-chave guardado longe do cofre.

## Visualização

- Arraste as divisórias para alargar a árvore (até 340 px) ou a visualização
  (até 600 px).
- "Tela cheia" dá a janela inteira à visualização; `Esc` volta.
- Em imagens: clique amplia, clique direito reduz, `Ctrl` + rolagem faz os
  dois e `Espaço` + arrasto move. Os botões `−` e `+` também valem, e o
  percentual volta ao ajuste.

## O texto aberto nunca vai para o disco

- Imagens (PNG, JPEG, GIF, WebP, BMP, TIFF; até 32 MiB) são exibidas direto da
  memória. A interface guarda cópia do que exibiu, então **trancar depois de ver
  uma imagem reinicia o app**, para descartá-la.
- Textos de até 5 MiB, em páginas de 128 KiB: só a página visível é decifrada, e
  o desfazer vale dentro dela.
- Arquivos de texto são abertos, editados e salvos direto da
  memória. Só o texto cifrado é gravado. "Novo arquivo" cria um texto que nunca
  existiu em claro em lugar nenhum.
- Rascunhos não salvos ficam cifrados na RAM (`src/memory.rs`).
- O app se relança pelo `systemd-run` com `MemorySwapMax=0`. Sem isso, a tela
  mostra um aviso.
- Core dumps não levam a memória, e todo bloco liberado é zerado.
- Trancar sozinho por inatividade salva os rascunhos antes. Fechar a janela
  **descarta** o que não foi salvo.

## Limites

- Não há recuperação de senha nem de arquivo-chave.
- O que está na tela está em claro na RAM. Continuam fora do alcance do app:
  a **hibernação** (grava a RAM sem cifrar, chaves inclusive), a memória do compositor de janelas,
  a área de transferência (gerenciadores de histórico gravam em disco),
  capturas de tela e malware na máquina.
- Arquivos importados já existiam em claro no disco, e "Extrair" grava em claro.
- **Zero fill não é confiável em SSD**, que remapeia blocos. Use disco cifrado
  (LUKS) desde antes, ou o apagamento seguro do SSD.
- Versões antigas de um arquivo ficam (cifradas) até "Liberar espaço".
- Guarda data de modificação e permissões `rwx`; dono, atributos estendidos e
  links simbólicos ficam de fora.
- O tamanho total do cofre é visível.

## Onde está cada coisa

| arquivo | o que faz |
|---|---|
| `src/vault.rs` | formato em disco e criptografia |
| `src/api.rs` | as globais `cofre` e `memoria`: o que os scripts pedem ao Rust |
| `src/content.rs` | texto em páginas cifradas e imagens servidas da RAM |
| `src/memory.rs` | textos cifrados em RAM, swap, core dump e memória zerada |
| `views/scripts/cofre.luau` | o comportamento da tela |
| `views/scripts/cofre.d.luau` | os tipos da API |
| `views/cofre.gv`, `views/styles/` | a interface |

Em debug, `views/` é lida do disco (`.gv` e `.gss` recarregam sozinhos; `.luau`
pede reinício). Em release ela vai **dentro do binário**, para que ninguém troque
o script que lê a sua senha editando um arquivo: use release com dados de verdade.
Um arquivo novo em `views/` precisa entrar na lista de `src/main.rs`.

```sh
cargo test       # formato, criptografia e o fluxo da tela
glacier test     # funções puras em Luau
```

---

# Especificação para redesign

> Escrita antes do design atual: não descreve o editor de texto.

Documento de entrada para gerar um novo design (Google Stitch). Descreve o que
o app faz hoje. O layout atual **não** é referência: pode ser refeito do zero.
As funções, os estados e os textos com significado de segurança precisam ficar.

## 1. Resumo para colar no Stitch

> Design a **desktop** app (window 1080×680, minimum 1000×520), dark theme, UI
> language **Brazilian Portuguese**. The app is "Cofre": an encrypted vault that
> stores a whole folder tree inside a single file, like a password-protected zip
> with a file explorer. Screens: (1) unlock an existing vault or create a new
> one; (2) a file explorer with folder tree, file list, text preview, search and
> file actions; (3) change password. It should feel calm, trustworthy and fast,
> like a native file manager, not like a web dashboard. Destructive actions need
> confirmation. Long operations (several seconds) need a visible busy state.

## 2. O produto

- Um **cofre** é um arquivo (`meu.cofre`) que contém pastas e arquivos cifrados.
- Para abrir: senha e, se o cofre foi criado assim, um **arquivo-chave**.
- Não existe recuperação de senha nem de arquivo-chave.
- Um único usuário, um cofre aberto por vez, tudo local: sem conta, sem rede.
- Público: quem quer guardar documentos sigilosos no próprio computador.

## 3. Como funciona (o que afeta o design)

| fato | consequência na tela |
|---|---|
| Abrir ou criar leva cerca de 5 s de propósito (derivação da chave) | precisa de estado de espera claro |
| Importar, extrair, liberar espaço e trocar senha podem demorar | mostrar o que está sendo processado (hoje: nome do arquivo atual, sem percentual) |
| Durante uma operação, todos os cliques são ignorados | os controles deveriam parecer desabilitados |
| Depois de aberto, navegar é instantâneo | sem telas de carregamento na navegação |
| Escolher arquivos e pastas usa o diálogo do sistema operacional | não desenhar um seletor de arquivos próprio |
| Arquivos só saem do cofre por "Extrair", que grava em claro no disco | deixar claro que extrair expõe o conteúdo |
| Tranca sozinho após 5 min sem clique ou digitação | a tela de entrada pode reaparecer a qualquer momento |

Ao trancar, nomes, lista, árvore, prévia, busca e campos de senha são apagados.

## 4. Telas

Há uma janela só, com o título "Cofre".

### 4.1 Entrada (cofre trancado)

Duas tarefas na mesma tela. Hoje elas dividem o mesmo campo de senha, o que
confunde; o redesign pode separá-las (abas ou dois passos).

**Abrir um cofre**

1. Campo "Senha ou frase-senha" (mascarado).
2. Botão **Abrir um cofre…** → diálogo do sistema para escolher o arquivo.
3. Se o cofre exige arquivo-chave, abre um segundo diálogo para escolhê-lo.
4. Espera: "Abrindo (derivando a chave)…".

**Criar um cofre**

1. Campo de senha e campo de repetição; mínimo de **16 caracteres**.
2. Opção marcável "Exigir também um arquivo-chave" (desmarcada por padrão).
3. Botão **Criar cofre…** → diálogo para salvar o cofre (sugere `meu.cofre`).
4. Com a opção marcada, segundo diálogo para salvar o arquivo-chave (sugere
   `meu.chave`, de preferência num pendrive).
5. Espera: "Criando o cofre (derivando a chave)…". Depois: "Cofre criado.".
6. Aviso permanente: "Não há recuperação: sem a senha (e o arquivo-chave), os
   dados se perdem."

**Erros possíveis**

- "Digite a senha antes de escolher o cofre."
- "A senha precisa de pelo menos 16 caracteres."
- "A confirmação não confere com a senha."
- "senha ou arquivo-chave incorretos"
- "este arquivo não é um cofre"
- "o cofre já está aberto em outro processo"
- "esse arquivo já existe; escolha outro nome"

Cancelar um diálogo volta à tela sem mensagem.

### 4.2 Explorador (cofre aberto)

**Navegação**

| elemento | comportamento |
|---|---|
| Caminho atual (ex.: `/documentos/notas`) | hoje é só texto; pode virar trilha clicável (função nova) |
| Subir | vai para a pasta acima |
| Árvore de pastas | só pastas; expande, recolhe e seleciona; raiz chamada `/` |
| Lista | conteúdo da pasta: **Nome**, **Tamanho**, **Modificado** (`AAAA-MM-DD`) |
| Ordenação | clique no cabeçalho; padrão: pastas primeiro, por nome |
| Clique | seleciona um item (seleção única) |
| Duplo clique ou **Abrir** | entra na pasta selecionada |
| Busca "Buscar no cofre" | filtra enquanto digita, em **todo** o cofre, pelo nome; máximo de 500 |
| Resultado de busca | mostra o caminho completo; abrir um arquivo leva à pasta dele |
| Contador | "N itens" |
| Pasta vazia | "Pasta vazia." (o mesmo texto aparece em busca sem resultado) |

**Prévia** (só com um arquivo selecionado): texto puro, até 32 KiB, com "…" se
cortado. Outros casos: "(arquivo vazio)" e "(arquivo binário: extraia para
abrir)". Não há prévia de imagem.

**Ações**

| ação | precisa de | comportamento |
|---|---|---|
| Adicionar arquivos | — | diálogo com seleção múltipla; entra na pasta atual |
| Adicionar pasta | — | diálogo de pastas; entra com todo o conteúdo |
| Extrair | — | extrai o item selecionado ou, sem seleção, a pasta atual; pede o destino |
| Nova pasta | campo "Nome" | cria na pasta atual |
| Renomear seleção | seleção e campo "Nome" | renomeia |
| Excluir | seleção | dois cliques: o botão vira "Confirmar exclusão"; qualquer outra ação cancela |
| Recortar | seleção | guarda o item; aparece "Recortado: nome" |
| Colar aqui | item recortado | move para a pasta atual; só aparece com algo recortado |
| Liberar espaço | — | reescreve o cofre e devolve o espaço de itens excluídos; informa "Liberados X." |
| Trocar senha | — | abre o painel da seção 4.3 |
| Trancar | — | volta à tela de entrada |

Ações sem a seleção necessária hoje não fazem nada e não avisam. No redesign,
devem aparecer desabilitadas.

Não existem: arrastar e soltar, menu de contexto, seleção múltipla, edição de
arquivos, atalhos de teclado, tema claro. Se o design os propuser, são funções
novas, a decidir.

**Retornos**

- Sucesso (toast): "N arquivo(s) adicionado(s)." / "N arquivo(s) extraído(s).",
  com "M ignorado(s), ex.: …" quando houver.
- Progresso: "Cifrando <arquivo>…", "Decifrando <arquivo>…",
  "Liberando espaço…".
- Erros (hoje uma linha no rodapé): "já existe um item com esse nome",
  "nome inválido", "não dá para mover uma pasta para dentro dela mesma",
  "dados corrompidos ou adulterados", erros de disco.

### 4.3 Trocar senha (cofre aberto)

Hoje é uma faixa que aparece sobre o explorador; pode virar um modal.

- "Senha nova (16+)" e "Repita a senha nova".
- Opção "Novo arquivo-chave". Desmarcada, o cofre passa a abrir **só com a
  senha**, mesmo que antes exigisse arquivo-chave. O design precisa dizer isso.
- **Confirmar troca**; espera "Cifrando tudo com a senha nova…".
- Sucesso: "Senha trocada. Cópias antigas do cofre ainda abrem com a anterior."
- Fechar o painel apaga os campos.

## 5. Problemas do design atual a resolver

- Três faixas de botões com o mesmo peso, sem hierarquia nem agrupamento.
- O campo "Nome" fica longe das ações e serve a duas delas.
- A opção de arquivo-chave é um botão com "☐/☑", não um controle de marcar.
- Nenhum estado desabilitado; o estado de espera é só uma linha de texto.
- A entrada mistura abrir e criar.

## 6. Restrições de implementação

A interface é feita em [glacier-ui](https://github.com/antoniofernandodj/glacier-ui)
(Rust sobre `iced`), não em HTML. O código HTML/CSS que o Stitch gerar serve só
de referência visual e será reescrito.

- Layout em linhas, colunas e painéis; sem posicionamento livre.
- Árvore e tabela são componentes prontos, com aparência pouco customizável na
  árvore.
- Preferir cores chapadas, bordas e cantos arredondados. Evitar desfoque,
  transparências sobrepostas e animações elaboradas.
- Poucos ícones e simples.
- Contraste mínimo WCAG AA (4,5:1).

Paleta atual, que pode ser trocada: fundo `#11111B`, superfície `#1E1E2E`,
borda `#313244`, texto `#CDD6F4`, texto secundário `#9399B2`, destaque
`#89B4FA`, perigo `#F38BA8`.
