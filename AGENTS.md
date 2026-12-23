# AGENTS.md

App [glacier-ui](https://github.com/antoniofernandodj/glacier-ui): GUI declarativa em Rust, com
markup `.gv`, estilo `.gss` e comportamento em Luau. A lib é nova e você provavelmente não a
conhece: **não deduza de HTML, CSS, Vue ou Slint**. Consulte antes de escrever.

## A referência vem pela CLI

```sh
glacier docs                  # os tópicos
glacier docs button           # a entrada de um widget ou função (tableview, fetch, confirm…)
glacier docs scripts          # um tópico inteiro
glacier docs buscar padding   # onde um termo aparece
```

| antes de… | leia |
|---|---|
| escrever a primeira tela | `sintaxe` e `conceitos` |
| usar uma tag que ainda não usou | `glacier docs <tag>` (`catalogo` para os atributos comuns) |
| montar um layout | `layout` |
| escrever `.gss` ou trocar cores | `gss`, `tema` |
| escrever Luau | `scripts`, `viewmodel`, e `glacier docs <função>` |
| usar componentes prontos (`@nome/…`, `glacier add`) | `bibliotecas` |
| testar | `testes` |
| investigar algo que não aparece | `armadilhas` |

## O ciclo, a cada mudança

```sh
glacier fmt                  # reindenta
glacier check --strict       # .gv/.gss: classe órfã, ação sem handler, propriedade desconhecida
glacier test --layout        # testes Luau e a geometria: acusa nó com área zero
glacier preview views/x.gv   # um PNG da tela ou do componente (`glacier docs previa`)
```

Só diga que uma tela está pronta depois dos três, e de abrir o app (`make run`).

## O modelo, em quatro linhas

- **`.gv` diz o que existe, `.gss` como aparece, `.luau` o que acontece.** Não misture.
- O que a tela mostra vem de chaves (`@chave`); o script escreve, o motor redesenha a tela.
- Estado de tela mora num `viewmodel` no `component`; dados e regras em
  `views/scripts/models/`. O `ctx` global é só para o que é do app inteiro.
- `views/` é lido em tempo de execução. `.gv` e `.gss` recarregam sozinhos; `.luau` pede reinício.

## Como se escreve

- Tags e atributos do motor em `minusculas`/`snake_case`; componente seu em `CamelCase`, com
  `link(rel = import, …)` no arquivo que o usa.
- `text("Olá, {nome}")`, e não `text(content = …)`.
- Estilo no `.gss`, com classe de nome de papel. Inline só valor vindo de dado, medida própria
  do widget (`size` de um `colorwheel`) e estrutura/ação.
- `::value = @x` liga nos dois sentidos; `:attr = expr` é expressão de uma via.
- Ação é sempre chamada: `on_click = salvar()`.
- Condição é expressão: `if @n > 0 && !@ocupado`, `@lista is empty`.
- Indentação de dois espaços.

## Armadilhas que falham em silêncio

- `fill` dentro de um ancestral `shrink` declarado colapsa; `height = fill` dentro de
  `scrollable` some.
- `padding` com três números vira zero; `align_x = left` não existe (`start`, `center`, `end`).
- Uma classe de biblioteca (`@ui-kit/…`) não existe no app: ajuste-a pelos `--tokens` do `:root`.
- Atributo de estilo inline vence a classe: a mudança no `.gss` parece não fazer nada.
- Uma chave que ninguém escreve renderiza vazio. JSON inválido num widget de coleção também.
- Texto só é falso quando vazio: `ctx.x = "false"` **liga** o `if`. Grave o booleano.
- Componente com nome de tag do motor nunca é alcançado.
- `background` numa caixa que enche a janela custa caro e não muda nada: a cor vem do
  `theme.json`.

## Convenções deste projeto

- Templates são `.gv`; folhas, `.gss`. Scripts são Luau `--!strict`, em `views/scripts/`.
- Os tipos do que o motor injeta estão em `views/scripts/glacier.d.luau`. Não acrescente nomes
  a `globals` no `.luaurc`: eles viram `any` e perdem o type-check.
- `glacier check --tipos` atualiza o `ctx.d.luau` depois de gravar uma chave nova.
- `.glacier/libs/` é cópia de terceiros: não edite; `glacier add` a troca inteira. Commite a pasta
  e o `glacier.lock`.
- Handler novo pede teste novo em `tests/`.

<!-- Regras do seu app vão daqui para baixo. -->
