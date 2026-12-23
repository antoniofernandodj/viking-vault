//! A global `cofre` que os scripts Luau enxergam. Aqui fica só o que precisa
//! ser Rust: o cofre aberto, as operações demoradas e a regra da senha.
//!
//! Operações demoradas voltam na hora, rodam numa thread e disparam a ação
//! `concluido`; o script então lê `cofre.resultado()`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use glacier_ui::ExternalSender;
use glacier_ui::mlua::{self, IntoLuaMulti, Lua, Table, Value};
use zeroize::Zeroizing;

use crate::content::{Content, MAX_IMAGE, MAX_TEXT};
use crate::memory;
use crate::vault::{self, Cost, Entry, Error, Report, Vault};

pub const MIN_PASSWORD: usize = 16;

type Outcome = Result<String, Error>;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Session {
    ui: ExternalSender,
    cost: Cost,
    vault: Mutex<Option<Vault>>,
    done: Mutex<Option<Outcome>>,
    busy: AtomicBool,
    pub content: Arc<Content>,
    /// Chamado ao trancar depois de uma imagem ter ido para a tela.
    restart: fn(),
    showed_image: AtomicBool,
}

impl Session {
    pub fn new(ui: ExternalSender, cost: Cost, restart: fn()) -> Arc<Self> {
        Arc::new(Self {
            ui,
            cost,
            vault: Mutex::new(None),
            done: Mutex::new(None),
            busy: AtomicBool::new(false),
            content: Arc::new(Content::new().expect("sem fonte de aleatoriedade")),
            restart,
            showed_image: AtomicBool::new(false),
        })
    }

    /// Atalhos dos testes, que não têm diálogo de arquivo para abrir um cofre.
    #[cfg(test)]
    pub fn set_vault(&self, vault: Vault) {
        *locked(&self.vault) = Some(vault);
    }

    #[cfg(test)]
    pub fn finish_with(&self, outcome: Outcome) {
        *locked(&self.done) = Some(outcome);
    }

    /// Acesso sem esperar: enquanto uma thread trabalha, a UI não pode travar.
    fn with<T>(&self, op: impl FnOnce(&mut Vault) -> Result<T, Error>) -> Result<T, Error> {
        if self.busy.load(Ordering::SeqCst) {
            return Err(Error("há uma operação em andamento".into()));
        }
        let mut guard = locked(&self.vault);
        match guard.as_mut() {
            Some(v) => op(v),
            None => Err(Error("o cofre está trancado".into())),
        }
    }

    fn start(
        self: &Arc<Self>,
        job: impl FnOnce(&Session) -> Outcome + Send + 'static,
    ) -> Result<(), Error> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(Error("há uma operação em andamento".into()));
        }
        let session = self.clone();
        std::thread::spawn(move || {
            // Um pânico não pode deixar a tela presa em "ocupado".
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&session)))
                .unwrap_or_else(|_| Err(Error("falha interna na operação".into())));
            *locked(&session.done) = Some(outcome);
            session.ui.click("concluido");
        });
        Ok(())
    }

    fn progress(&self, verb: &str, name: &str) {
        self.ui
            .patch(vec![("status".into(), format!("{verb} {name}…"))]);
    }
}

fn check_password(password: &str) -> Result<(), Error> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(Error(format!(
            "A senha precisa de pelo menos {MIN_PASSWORD} caracteres."
        )));
    }
    Ok(())
}

/// Gera o arquivo-chave no caminho pedido e devolve o resumo dele.
fn new_keyfile(path: Option<&PathBuf>) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
    let Some(path) = path else {
        return Ok(None);
    };
    vault::generate_keyfile(path)?;
    Ok(Some(vault::read_keyfile(path)?))
}

fn summary(verb: &str, report: &Report) -> String {
    let mut text = format!("{} arquivo(s) {verb}.", report.files);
    if let Some(first) = report.skipped.first() {
        text += &format!(" {} ignorado(s), ex.: {first}", report.skipped.len());
    }
    text
}

fn entry(lua: &Lua, e: &Entry) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("id", e.id)?;
    t.set("nome", e.name.as_str())?;
    t.set("pasta", e.is_dir)?;
    t.set("tamanho", e.size)?;
    t.set("modificado", e.modified)?;
    Ok(t)
}

fn entries(lua: &Lua, list: &[Entry]) -> mlua::Result<Table> {
    lua.create_sequence_from(
        list.iter()
            .map(|e| entry(lua, e))
            .collect::<mlua::Result<Vec<_>>>()?,
    )
}

/// Convenção das operações: `nil` é sucesso, texto é o erro.
fn message(result: Result<(), Error>) -> Option<String> {
    result.err().map(|e| e.0)
}

/// Instala a global `cofre` numa VM.
pub fn install(lua: &Lua, session: Arc<Session>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    macro_rules! function {
        ($name:literal, $lua:ident, $s:ident, $args:pat, $types:ty, $body:expr) => {{
            let $s = session.clone();
            api.set(
                $name,
                lua.create_function(move |$lua, $args: $types| {
                    let _ = (&$lua, &$s);
                    $body
                })?,
            )?;
        }};
    }

    function!("aberto", lua, s, (), (), Ok(s.with(|_| Ok(())).is_ok()));
    function!("ocupado", lua, s, (), (), Ok(s.busy.load(Ordering::SeqCst)));

    // ── Operações demoradas ────────────────────────────────────────────────
    function!(
        "criar",
        lua,
        s,
        (path, password, key_path),
        (PathBuf, String, Option<PathBuf>),
        {
            let password = Zeroizing::new(password);
            Ok(message(check_password(&password).and_then(|()| {
                s.start(move |s| {
                    // Antes do arquivo-chave, para não deixar um órfão para trás.
                    if path.exists() {
                        return Err(Error("esse arquivo já existe; escolha outro nome".into()));
                    }
                    let key = new_keyfile(key_path.as_ref())?;
                    let new = Vault::create(&path, password.as_bytes(), key.as_deref(), s.cost)?;
                    *locked(&s.vault) = Some(new);
                    Ok("Cofre criado.".into())
                })
            })))
        }
    );
    function!("precisa_chave", lua, s, path, PathBuf, {
        match Vault::needs_keyfile(&path) {
            Ok(needs) => (needs, Value::Nil).into_lua_multi(lua),
            Err(e) => (Value::Nil, e.0).into_lua_multi(lua),
        }
    });
    function!(
        "abrir",
        lua,
        s,
        (path, password, key_path),
        (PathBuf, String, Option<PathBuf>),
        {
            let password = Zeroizing::new(password);
            Ok(message(s.start(move |s| {
                let key = key_path.as_deref().map(vault::read_keyfile).transpose()?;
                let opened = Vault::open(&path, password.as_bytes(), key.as_deref())?;
                *locked(&s.vault) = Some(opened);
                Ok(String::new())
            })))
        }
    );
    function!(
        "importar",
        lua,
        s,
        (parent, sources),
        (u64, Vec<PathBuf>),
        {
            Ok(message(s.start(move |s| {
                let mut guard = locked(&s.vault);
                let v = guard
                    .as_mut()
                    .ok_or_else(|| Error("o cofre está trancado".into()))?;
                let report =
                    v.import(parent, &sources, &mut |name| s.progress("Cifrando", name))?;
                Ok(summary("adicionado(s)", &report))
            })))
        }
    );
    // O `pick_folder` do Luau escolhe uma só; o diálogo de várias fica aqui.
    function!("importar_pastas", lua, s, parent, u64, {
        Ok(message(s.start(move |s| {
            let Some(sources) = rfd::FileDialog::new()
                .set_title("Adicionar ao cofre")
                .pick_folders()
            else {
                return Ok(String::new());
            };
            let mut guard = locked(&s.vault);
            let v = guard
                .as_mut()
                .ok_or_else(|| Error("o cofre está trancado".into()))?;
            let report = v.import(parent, &sources, &mut |name| s.progress("Cifrando", name))?;
            Ok(summary("adicionado(s)", &report))
        })))
    });
    function!("extrair", lua, s, (id, destination), (u64, PathBuf), {
        Ok(message(s.start(move |s| {
            let guard = locked(&s.vault);
            let v = guard
                .as_ref()
                .ok_or_else(|| Error("o cofre está trancado".into()))?;
            let report = v.export(id, &destination, &mut |name| s.progress("Decifrando", name))?;
            Ok(summary("extraído(s)", &report))
        })))
    });
    function!("liberar_espaco", lua, s, (), (), {
        Ok(message(s.start(move |s| {
            let mut guard = locked(&s.vault);
            let v = guard
                .as_mut()
                .ok_or_else(|| Error("o cofre está trancado".into()))?;
            let before = std::fs::metadata(v.path())?.len();
            v.compact()?;
            let after = std::fs::metadata(v.path())?.len();
            Ok(format!("{}", before.saturating_sub(after)))
        })))
    });
    function!(
        "trocar_senha",
        lua,
        s,
        (password, key_path),
        (String, Option<PathBuf>),
        {
            let password = Zeroizing::new(password);
            Ok(message(check_password(&password).and_then(|()| {
                s.start(move |s| {
                    let key = new_keyfile(key_path.as_ref())?;
                    let mut guard = locked(&s.vault);
                    let v = guard
                        .as_mut()
                        .ok_or_else(|| Error("o cofre está trancado".into()))?;
                    v.change_password(password.as_bytes(), key.as_deref(), s.cost)?;
                    Ok("Senha trocada. Cópias antigas do cofre ainda abrem com a anterior.".into())
                })
            })))
        }
    );
    function!("resultado", lua, s, (), (), {
        let Some(outcome) = locked(&s.done).take() else {
            return Ok(Value::Nil);
        };
        s.busy.store(false, Ordering::SeqCst);
        let t = lua.create_table()?;
        t.set("ok", outcome.is_ok())?;
        t.set("mensagem", outcome.unwrap_or_else(|e| e.0))?;
        Ok(Value::Table(t))
    });

    // ── Operações imediatas ────────────────────────────────────────────────
    function!("trancar", lua, s, (), (), {
        if s.busy.load(Ordering::SeqCst) {
            return Ok(false);
        }
        *locked(&s.vault) = None;
        s.content.clear();
        if s.showed_image.swap(false, Ordering::SeqCst) {
            (s.restart)();
        }
        Ok(true)
    });
    function!("listar", lua, s, dir, u64, {
        entries(lua, &s.with(|v| Ok(v.list(dir))).unwrap_or_default())
    });
    function!("buscar", lua, s, (term, limit), (String, usize), {
        entries(
            lua,
            &s.with(|v| Ok(v.search(&term, limit))).unwrap_or_default(),
        )
    });
    function!("item", lua, s, id, u64, {
        match s.with(|v| Ok(v.get(id))) {
            Ok(Some(e)) => Ok(Value::Table(entry(lua, &e)?)),
            _ => Ok(Value::Nil),
        }
    });
    function!(
        "pai",
        lua,
        s,
        id,
        u64,
        Ok(s.with(|v| Ok(v.parent(id))).unwrap_or(vault::ROOT))
    );
    function!("caminho", lua, s, id, u64, {
        Ok(s.with(|v| Ok(v.full_path(id))).unwrap_or_default())
    });
    // Texto e se foi cortado; `nil` quando é binário.
    function!("previa", lua, s, (id, limit), (u64, usize), {
        let data = match s.with(|v| v.read_prefix(id, limit + 1)) {
            Ok(data) => data,
            Err(e) => return (e.0, false).into_lua_multi(lua),
        };
        let cut = data.len() > limit;
        let data = &data[..data.len().min(limit)];
        let text = match std::str::from_utf8(data) {
            Ok(t) => Some(t),
            // O corte pode cair no meio de um caractere.
            Err(e) if cut && e.error_len().is_none() => {
                std::str::from_utf8(&data[..e.valid_up_to()]).ok()
            }
            Err(_) => None,
        };
        match text.filter(|t| !t.contains('\0')) {
            Some(t) => (t, cut).into_lua_multi(lua),
            None => (Value::Nil, cut).into_lua_multi(lua),
        }
    });
    function!("criar_pasta", lua, s, (parent, name), (u64, String), {
        Ok(message(s.with(|v| v.mkdir(parent, &name).map(|_| ()))))
    });
    function!("renomear", lua, s, (id, name), (u64, String), {
        Ok(message(s.with(|v| v.rename(id, &name))))
    });
    function!("mover", lua, s, (id, destination), (u64, u64), {
        Ok(message(s.with(|v| v.move_item(id, destination))))
    });
    function!(
        "excluir",
        lua,
        s,
        id,
        u64,
        Ok(message(s.with(|v| v.remove(id))))
    );

    // ── Texto e imagem: tudo em memória ────────────────────────────────────
    // Abre o texto (ou reaproveita o rascunho) e diz quantas páginas tem.
    function!("texto_abrir", lua, s, id, u64, {
        if let Some(pages) = s.content.page_count(id) {
            return (pages, Value::Nil).into_lua_multi(lua);
        }
        let loaded = s.with(|v| {
            let item = v.get(id).filter(|e| !e.is_dir);
            let item = item.ok_or_else(|| Error("não é um arquivo".into()))?;
            if item.size > MAX_TEXT as u64 {
                return Err(Error("grande demais para abrir (limite de 5 MiB)".into()));
            }
            let data = v.read_prefix(id, MAX_TEXT)?;
            match std::str::from_utf8(&data) {
                Ok(text) if !text.contains('\0') => s.content.load(id, text),
                _ => Err(Error("não é um arquivo de texto".into())),
            }
        });
        match loaded {
            Ok(pages) => (pages, Value::Nil).into_lua_multi(lua),
            Err(e) => (Value::Nil, e.0).into_lua_multi(lua),
        }
    });
    // As páginas contam a partir de 1 no Luau.
    function!("texto_pagina", lua, s, (id, page), (u64, usize), {
        match s.content.page(id, page.saturating_sub(1)) {
            Some(text) => Ok(Value::String(lua.create_string(&*text)?)),
            None => Ok(Value::Nil),
        }
    });
    function!(
        "texto_mudar",
        lua,
        s,
        (id, page, text),
        (u64, usize, mlua::String),
        {
            Ok(message(s.content.set_page(
                id,
                page.saturating_sub(1),
                &text.as_bytes(),
            )))
        }
    );
    function!("texto_salvar", lua, s, id, u64, {
        Ok(message(s.content.join(id).and_then(|text| {
            s.with(|v| v.write_file(id, &text))?;
            s.content.saved(id);
            Ok(())
        })))
    });
    function!("texto_fechar", lua, s, id, u64, {
        s.content.close(id);
        Ok(())
    });
    function!("texto_pendentes", lua, s, (), (), Ok(s.content.pending()));
    function!("novo_arquivo", lua, s, (parent, name), (u64, String), {
        match s.with(|v| v.create_file(parent, &name)) {
            Ok(id) => (id, Value::Nil).into_lua_multi(lua),
            Err(e) => (Value::Nil, e.0).into_lua_multi(lua),
        }
    });
    // O caminho `mem:` da imagem; `nil, nil` se o arquivo não for uma.
    function!("imagem", lua, s, id, u64, {
        let offered = s.with(|v| {
            let Some(item) = v.get(id).filter(|e| !e.is_dir) else {
                return Ok(None);
            };
            let start = v.read_prefix(id, 64)?;
            if image::guess_format(&start).is_err() {
                return Ok(None);
            }
            if item.size > MAX_IMAGE {
                return Err(Error("imagem grande demais (limite de 32 MiB)".into()));
            }
            // A data e o tamanho entram no nome, para o cache não repetir outra.
            let name = format!("mem:{id}-{}-{}", item.modified, item.size);
            let data = v.read_prefix(id, item.size as usize)?;
            Ok(s.content.offer_image(name.clone(), data)?.then_some(name))
        });
        match offered {
            Ok(name) => {
                if name.is_some() {
                    s.showed_image.store(true, Ordering::SeqCst);
                }
                (name, Value::Nil).into_lua_multi(lua)
            }
            Err(e) => (Value::Nil, e.0).into_lua_multi(lua),
        }
    });
    function!("nome", lua, s, (), (), {
        Ok(s.with(|v| {
            Ok(v.path()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()))
        })
        .ok()
        .flatten())
    });
    // Zera o que o Luau já não usa; o alocador apaga o conteúdo liberado.
    function!("limpar", lua, s, (), (), {
        lua.gc_collect()?;
        lua.gc_collect()
    });
    // Põe uma ação na fila: ela roda depois de a tela ser redesenhada.
    function!("depois", lua, s, action, String, {
        s.ui.click(action);
        Ok(())
    });
    function!("sem_swap", lua, s, (), (), Ok(memory::swap_is_blocked()));

    lua.globals().set("cofre", api)
}
