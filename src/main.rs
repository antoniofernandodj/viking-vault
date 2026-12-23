mod api;
mod content;
mod memory;
#[cfg(test)]
mod tests;
mod vault;

use std::sync::Arc;

use glacier_ui::{AssetSource, GlacierDaemon, external};

use crate::api::Session;
use crate::content::MemoryAssets;
use crate::vault::Cost;

#[global_allocator]
static ALLOCATOR: memory::ZeroingAllocator = memory::ZeroingAllocator;

/// Telas e scripts dentro do binário. O script vê a senha e o conteúdo do
/// cofre e tem acesso à rede: numa versão de uso, ninguém pode trocá-lo
/// editando um arquivo. Arquivo novo em `views/` precisa entrar nesta lista.
#[cfg(any(test, not(debug_assertions)))]
fn embedded() -> glacier_ui::EmbeddedAssets {
    glacier_ui::embed_assets!(
        "views/cofre.gv",
        "views/scripts/cofre.luau",
        "views/scripts/models/formato.luau",
        "views/styles/app.gss",
        "views/styles/theme.json",
        "views/icons/cadeado.svg",
        "views/icons/pasta.svg",
        "views/icons/arquivo.svg",
        "views/icons/alerta.svg",
    )
}

fn main() -> glacier_ui::iced::Result {
    // Antes de qualquer senha: pode relançar o processo.
    memory::forbid_swap();
    memory::forbid_core_dumps();

    // O canal precisa existir antes de `run()`.
    let session = Session::new(external::sender(), Cost::default(), memory::restart);

    // Em debug as telas vêm do disco, com hot-reload.
    #[cfg(debug_assertions)]
    let files: Arc<dyn AssetSource> = Arc::new(glacier_ui::DiskAssets);
    #[cfg(not(debug_assertions))]
    let files: Arc<dyn AssetSource> = Arc::new(embedded());
    let assets = MemoryAssets {
        files,
        content: session.content.clone(),
    };

    GlacierDaemon::new()
        .lua_extension(move |lua: &glacier_ui::mlua::Lua| api::install(lua, session.clone()))
        .assets(Arc::new(assets))
        .main_template("views/cofre.gv")
        .run()
}
