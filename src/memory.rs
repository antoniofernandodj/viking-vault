//! Proteção do que está em RAM.
//!
//! - [`Vault`](Store): guarda textos **cifrados** enquanto não estão na tela.
//! - [`ZeroingAllocator`]: zera toda memória do processo ao liberá-la.
//! - [`forbid_swap`] e [`forbid_core_dumps`]: impedem o sistema de gravar a
//!   memória no disco.
//!
//! Nada disso cifra o que está visível: enquanto um texto está no editor, ele
//! está em claro na RAM. A defesa desse trecho é o swap proibido.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::vault::{self, Error};

/// Textos cifrados com uma chave que só existe enquanto o processo vive.
pub struct Store {
    // No heap, para ter um endereço fixo que o `mlock` consiga prender.
    key: Box<[u8; 32]>,
    items: Mutex<HashMap<String, Vec<u8>>>,
}

impl Store {
    pub fn new() -> Result<Self, Error> {
        let mut key = Box::new([0u8; 32]);
        getrandom::fill(key.as_mut())
            .map_err(|e| Error(format!("sem fonte de aleatoriedade: {e}")))?;
        // SAFETY: o ponteiro e o tamanho são os do próprio Box, que não se move.
        #[cfg(unix)]
        unsafe {
            libc::mlock(key.as_ptr().cast(), key.len());
        }
        Ok(Self {
            key,
            items: Mutex::default(),
        })
    }

    fn items(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<u8>>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, name: &str, text: &[u8]) -> Result<(), Error> {
        let sealed = vault::seal(&self.key, name.as_bytes(), text)?;
        self.items().insert(name.to_string(), sealed);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Zeroizing<Vec<u8>>> {
        let items = self.items();
        vault::unseal(&self.key, name.as_bytes(), items.get(name)?).ok()
    }

    pub fn remove(&self, name: &str) {
        self.items().remove(name);
    }

    pub fn clear(&self) {
        self.items().clear();
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(self.key.as_mut());
    }
}

/// Zera o que é liberado, para que cópias de texto feitas pela interface não
/// fiquem sobrando na memória. O `realloc` padrão passa por `alloc` e
/// `dealloc`, então o bloco antigo também é zerado.
pub struct ZeroingAllocator;

// SAFETY: repassa tudo ao alocador do sistema; só escreve no bloco antes de
// devolvê-lo, quando ele ainda é nosso.
unsafe impl GlobalAlloc for ZeroingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            std::ptr::write_bytes(ptr, 0, layout.size());
            std::hint::black_box(ptr);
            System.dealloc(ptr, layout);
        }
    }
}

/// Um crash não pode despejar a memória num arquivo. Não usa
/// `PR_SET_DUMPABLE`, que quebraria o diálogo de arquivos do sistema.
pub fn forbid_core_dumps() {
    #[cfg(target_os = "linux")]
    {
        // Nenhum mapeamento de memória entra num eventual dump.
        let _ = std::fs::write("/proc/self/coredump_filter", "0");
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: estrutura válida e viva durante a chamada.
        unsafe {
            libc::setrlimit(libc::RLIMIT_CORE, &none);
        }
    }
}

/// `true` quando o sistema não pode mandar este processo para o swap.
pub fn swap_is_blocked() -> bool {
    let none_active = std::fs::read_to_string("/proc/swaps").is_ok_and(|s| s.lines().count() <= 1);
    let limited = std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|cgroup| {
        cgroup
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .and_then(|path| {
                std::fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.swap.max")).ok()
            })
            .is_some_and(|max| max.trim() == "0")
    });
    none_active || limited
}

/// Relança o programa num escopo do systemd com `MemorySwapMax=0`. Se não der
/// (sem systemd), segue como está, e a tela avisa.
pub fn forbid_swap() {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        const MARK: &str = "COFRE_SEM_SWAP";
        if swap_is_blocked() || std::env::var_os(MARK).is_some() {
            return;
        }
        let scope = [
            "--user",
            "--scope",
            "--quiet",
            "-p",
            "MemorySwapMax=0",
            "--",
        ];
        let works = std::process::Command::new("systemd-run")
            .args(scope)
            .arg("true")
            .status()
            .is_ok_and(|s| s.success());
        let (true, Ok(exe)) = (works, std::env::current_exe()) else {
            return;
        };
        // Só volta daqui se o `exec` falhar.
        let error = std::process::Command::new("systemd-run")
            .args(scope)
            .arg(exe)
            .args(std::env::args_os().skip(1))
            .env(MARK, "1")
            .exec();
        eprintln!("não foi possível proibir o swap: {error}");
    }
}

/// Troca o processo por um novo. É o único jeito de apagar as imagens que a
/// interface guarda em cache até o fim do processo.
pub fn restart() {
    #[cfg(unix)]
    if let Ok(exe) = std::env::current_exe() {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .exec();
        eprintln!("não foi possível reiniciar: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_keeps_only_ciphertext() {
        let store = Store::new().unwrap();
        store.set("a", b"texto muito secreto").unwrap();
        let raw = store.items()["a"].clone();
        assert!(!raw.windows(7).any(|w| w == b"secreto"));
        assert_eq!(&store.get("a").unwrap()[..], b"texto muito secreto");
        // O conteúdo está amarrado ao nome: não dá para trocar de lugar.
        store.items().insert("b".into(), raw);
        assert!(store.get("b").is_none());
        store.clear();
        assert!(store.get("a").is_none());
    }
}
