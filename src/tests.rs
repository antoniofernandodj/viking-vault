//! O fluxo inteiro, sem janela: a tela, o script Luau e a API reais.

use std::sync::Arc;
use std::time::{Duration, Instant};

use glacier_ui::iced::widget::text_editor::{Action, Edit};
use glacier_ui::widget::InputFlavor;
use glacier_ui::{EngineMessage, GlacierUI, external, mlua};

use crate::api::{self, Session};
use crate::vault::{Cost, ROOT, Vault};

const CHEAP: Cost = Cost {
    memory_kib: 64,
    passes: 1,
    lanes: 1,
};

fn click(ui: &mut GlacierUI, action: &str) {
    let _ = ui.dispatch(&EngineMessage::UiClick(action.into()));
}

fn send(ui: &mut GlacierUI, action: &str, value: &str) {
    let _ = ui.dispatch(&EngineMessage::UiInputChanged {
        action: action.into(),
        value: value.into(),
    });
}

fn read(ui: &GlacierUI, key: &str) -> String {
    ui.context()
        .get(key)
        .map(|v| v.to_string())
        .unwrap_or_default()
}

/// `register_lua_extension` vale para o processo: um teste de tela por vez.
static SCREEN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Seleciona e entrega as continuações que, no app, chegam pela fila.
fn select(ui: &mut GlacierUI, id: u64) {
    send(ui, "selecionar", &id.to_string());
    settle(ui);
}

fn settle(ui: &mut GlacierUI) {
    click(ui, "campo_vazio");
    click(ui, "montar_campo");
}

/// Uma tecla no editor.
fn type_char(ui: &mut GlacierUI, c: char) {
    let _ = ui.dispatch(&EngineMessage::UiEditorAction {
        binding: "texto".into(),
        on_change: "editou".into(),
        action: Action::Edit(Edit::Insert(c)),
        readonly: false,
        single_line: false,
    });
}

/// O "Desfazer" do menu de contexto do editor.
fn undo(ui: &mut GlacierUI) {
    let _ = ui.dispatch(&EngineMessage::OpenInputContextMenu {
        binding: "texto".into(),
        on_change: "editou".into(),
        flavor: InputFlavor::MultilineEditor,
        menu_class: None,
        widget_id: "texto".into(),
    });
    click_menu(ui, "__gv_edit:undo");
}

fn click_menu(ui: &mut GlacierUI, action: &str) {
    let _ = ui.dispatch(&EngineMessage::MenuItemClick(action.into()));
}

/// Espera a thread da operação entregar o resultado ao script.
fn finish(ui: &mut GlacierUI) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while read(ui, "ocupado") == "1" {
        assert!(Instant::now() < deadline, "a operação não terminou");
        std::thread::sleep(Duration::from_millis(10));
        click(ui, "concluido");
    }
}

fn start() -> GlacierUI {
    let mut ui = GlacierUI::new().with_asset_source(Arc::new(crate::embedded()));
    ui.register_component("cofre", "views/cofre.gv").unwrap();
    ui.set_initial_screen("cofre");
    ui
}

/// Um teste só: a extensão Luau é registrada para o processo inteiro.
#[test]
fn navigation_search_edit_password_and_lock() {
    let _screen = SCREEN.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.cofre");
    let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap();
    let docs = v.mkdir(ROOT, "meus documentos").unwrap();
    let note = tmp.path().join("nota.txt");
    std::fs::write(&note, "ola mundo").unwrap();
    v.import(docs, &[note], &mut |_| {}).unwrap();
    let file = v.list(docs)[0].id;
    drop(v);

    let session = Session::new(external::sender(), CHEAP, || {});
    let hold = session.clone();
    glacier_ui::register_lua_extension(move |lua: &mlua::Lua| api::install(lua, hold.clone()));

    // Aberto "por fora": o diálogo de arquivo não existe num teste.
    session.set_vault(Vault::open(&path, b"s", None).unwrap());
    let mut ui = start();
    assert_eq!(read(&ui, "erro"), "");
    // Como se a thread de "abrir" tivesse terminado.
    session.finish_with(Ok(String::new()));
    click(&mut ui, "concluido");
    assert_eq!(read(&ui, "erro"), "");
    assert_eq!(read(&ui, "aberto"), "1");
    assert!(read(&ui, "linhas").contains("meus documentos"));

    // Duplo-clique numa pasta entra nela.
    select(&mut ui, docs);
    select(&mut ui, docs);
    assert!(read(&ui, "trilha").contains("meus documentos"));
    assert_eq!(read(&ui, "pasta_sel"), format!("0/{docs}"));

    select(&mut ui, file);
    assert_eq!(read(&ui, "texto"), "ola mundo");
    assert!(read(&ui, "linhas").contains("9 B"));
    assert_eq!(read(&ui, "alterado"), "");

    click(&mut ui, "subir");
    settle(&mut ui);
    assert_eq!(read(&ui, "texto"), "");
    assert_eq!(read(&ui, "editor"), "");
    send(&mut ui, "mudar_busca", "NOTA");
    assert!(read(&ui, "linhas").contains("/meus documentos/nota.txt"));

    send(&mut ui, "escolher_pasta", &format!("0/{docs}"));
    send(&mut ui, "mudar_nome", "  nova ");
    click(&mut ui, "nova_pasta");
    assert!(read(&ui, "linhas").contains("nova"));
    assert_eq!(read(&ui, "nome"), "");

    // Um texto que nasce dentro do cofre.
    send(&mut ui, "mudar_nome", "segredo.txt");
    click(&mut ui, "novo_arquivo");
    settle(&mut ui);
    assert_eq!(read(&ui, "editor"), "1");
    type_char(&mut ui, 'Z');
    assert_eq!(read(&ui, "texto"), "Z");
    assert_eq!(read(&ui, "alterado"), "1");
    // O desfazer funciona no próprio arquivo…
    undo(&mut ui);
    assert_eq!(read(&ui, "texto"), "");
    type_char(&mut ui, 'Q');

    // …e não carrega nada para o arquivo seguinte.
    select(&mut ui, file);
    assert_eq!(read(&ui, "texto"), "ola mundo");
    undo(&mut ui);
    assert_eq!(read(&ui, "texto"), "ola mundo");

    // O rascunho não salvo voltou da memória cifrada, e salvar grava no cofre.
    let fresh = rows(&ui, "segredo.txt");
    select(&mut ui, fresh);
    assert_eq!(read(&ui, "texto"), "Q");
    assert_eq!(read(&ui, "alterado"), "1");
    click(&mut ui, "salvar");
    assert_eq!(read(&ui, "erro"), "");
    assert_eq!(read(&ui, "alterado"), "");
    select(&mut ui, file);

    // Excluir pede confirmação.
    send(&mut ui, "selecionar", &file.to_string());
    click(&mut ui, "excluir");
    assert!(read(&ui, "linhas").contains("nota.txt"));
    click(&mut ui, "excluir");
    assert!(!read(&ui, "linhas").contains("nota.txt"));

    // Recortar e colar.
    settle(&mut ui);
    let folder = rows(&ui, "nova");
    select(&mut ui, folder);
    click(&mut ui, "recortar");
    assert_eq!(read(&ui, "recorte"), "nova");
    click(&mut ui, "subir");
    click(&mut ui, "colar");
    assert_eq!(read(&ui, "recorte"), "");
    assert!(read(&ui, "linhas").contains("nova"));

    // Liberar espaço passa pela thread.
    click(&mut ui, "compactar");
    finish(&mut ui);
    assert_eq!(read(&ui, "erro"), "");

    // Senha curta é recusada; uma boa troca a senha de verdade.
    click(&mut ui, "painel_senha");
    settle(&mut ui);
    send(&mut ui, "mudar_senha", "curta");
    send(&mut ui, "mudar_confirmacao", "curta");
    click(&mut ui, "trocar_senha");
    assert!(read(&ui, "erro").contains("pelo menos"));
    send(&mut ui, "mudar_senha", "uma senha bem comprida");
    send(&mut ui, "mudar_confirmacao", "uma senha bem comprida");
    click(&mut ui, "trocar_senha");
    assert_eq!(read(&ui, "senha"), "");
    finish(&mut ui);
    assert_eq!(read(&ui, "erro"), "");

    // Trancar com um arquivo aberto não deixa o texto no campo.
    send(&mut ui, "escolher_pasta", &format!("0/{docs}"));
    let fresh = rows(&ui, "segredo.txt");
    select(&mut ui, fresh);
    assert_eq!(read(&ui, "texto"), "Q");
    click(&mut ui, "trancar");
    settle(&mut ui);
    assert_eq!(read(&ui, "aberto"), "");
    for key in [
        "linhas",
        "arvore",
        "texto",
        "senha",
        "trilha",
        "editor_nome",
    ] {
        let value = read(&ui, key);
        assert!(!value.contains("nova") && !value.contains('Q') && !value.contains("segredo"));
    }
    // O buffer que o motor guarda para o campo também ficou vazio.
    type_char(&mut ui, 'x');
    assert_eq!(read(&ui, "texto"), "x");

    drop(session);
    let v = Vault::open(&path, b"uma senha bem comprida", None).unwrap();
    let saved = v.search("segredo", 1)[0].id;
    assert_eq!(&v.read_prefix(saved, 16).unwrap()[..], b"Q");
}

/// O id da linha da lista cujo nome é `name`.
fn rows(ui: &GlacierUI, name: &str) -> u64 {
    let rows: serde_json::Value = serde_json::from_str(&read(ui, "linhas")).unwrap();
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["nome"] == name)
        .unwrap_or_else(|| panic!("sem a linha {name}"))["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn a_long_text_is_paged_and_an_image_is_shown_from_memory() {
    let _screen = SCREEN.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.cofre");
    let mut v = Vault::create(&path, b"uma senha bem comprida", None, CHEAP).unwrap();
    let long = "uma linha qualquer do texto\n".repeat(20_000);
    let text = v.create_file(ROOT, "longo.txt").unwrap();
    v.write_file(text, long.as_bytes()).unwrap();
    // Só o cabeçalho PNG importa aqui: quem decodifica os pixels é a janela.
    let mut png = Vec::new();
    image::RgbImage::new(3, 2)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let picture = v.create_file(ROOT, "foto.png").unwrap();
    v.write_file(picture, &png).unwrap();

    let session = Session::new(external::sender(), CHEAP, || {});
    let hold = session.clone();
    glacier_ui::register_lua_extension(move |lua: &mlua::Lua| api::install(lua, hold.clone()));
    let mut ui = start();
    session.set_vault(v);
    session.finish_with(Ok(String::new()));
    click(&mut ui, "concluido");

    select(&mut ui, picture);
    assert!(read(&ui, "imagem").starts_with("mem:"));
    assert_eq!(read(&ui, "editor"), "");

    click(&mut ui, "aumentar_zoom");
    assert_eq!(read(&ui, "zoom"), "1.25");
    // O que a imagem publica num clique.
    click(&mut ui, "mudar_zoom([1.5625])");
    assert_eq!(read(&ui, "erro"), "");
    assert_eq!(read(&ui, "zoom"), "1.5625");
    click(&mut ui, "mudar_zoom([99])");
    assert_eq!(read(&ui, "zoom"), "8");
    click(&mut ui, "tela_cheia");
    assert_eq!(read(&ui, "paineis"), "fill");
    click(&mut ui, "sair_da_tela_cheia");
    assert_eq!(read(&ui, "paineis"), "230 fill 420");
    assert_eq!(read(&ui, "cheia"), "");

    select(&mut ui, text);
    assert_eq!(read(&ui, "imagem"), "");
    assert_eq!(read(&ui, "zoom"), "1");
    assert_eq!(read(&ui, "pagina"), "1 / 5");
    assert!(long.starts_with(&read(&ui, "texto")));

    let first = read(&ui, "texto");
    type_char(&mut ui, 'Y');
    click(&mut ui, "tela_cheia");
    assert!(read(&ui, "texto").starts_with('Y'));
    undo(&mut ui);
    assert_eq!(read(&ui, "texto"), first);
    click(&mut ui, "tela_cheia");

    // Edita a primeira página, visita a segunda e salva de lá.
    type_char(&mut ui, 'X');
    click(&mut ui, "pagina_seguinte");
    settle(&mut ui);
    assert_eq!(read(&ui, "pagina"), "2 / 5");
    assert_eq!(read(&ui, "alterado"), "1");
    let second = read(&ui, "texto");
    undo(&mut ui);
    assert_eq!(read(&ui, "texto"), second);
    click(&mut ui, "salvar");
    assert_eq!(read(&ui, "erro"), "");
    assert_eq!(read(&ui, "alterado"), "");

    click(&mut ui, "trancar");
    settle(&mut ui);
    assert_eq!(read(&ui, "aberto"), "");
    let v = Vault::open(&path, b"uma senha bem comprida", None).unwrap();
    let saved = v.read_prefix(text, 1 << 20).unwrap();
    assert_eq!(&saved[..], format!("X{long}").as_bytes());
}
