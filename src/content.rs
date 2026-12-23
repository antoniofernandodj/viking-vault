//! O conteúdo de arquivos abertos na tela, que nunca passa pelo disco em claro.
//!
//! - **Texto** é cortado em páginas guardadas cifradas em RAM; só a visível é
//!   decifrada. A `iced` calcula a tipografia do texto inteiro que recebe
//!   (cerca de 2 s por MiB), então um arquivo grande não cabe num campo só.
//! - **Imagem** é entregue à interface por um caminho `mem:`, direto da RAM.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use glacier_ui::AssetSource;
use zeroize::Zeroizing;

use crate::memory::Store;
use crate::vault::Error;

pub const MAX_TEXT: usize = 5 << 20;
pub const MAX_IMAGE: u64 = 32 << 20;
const MAX_PIXELS: u64 = 40_000_000;
const PAGE: usize = 128 << 10;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Corta depois de uma quebra de linha; juntar as páginas devolve o original.
fn split_pages(text: &str) -> Vec<&str> {
    let mut pages = Vec::new();
    let mut rest = text;
    while rest.len() > PAGE {
        let mut at = PAGE;
        while !rest.is_char_boundary(at) {
            at -= 1;
        }
        let at = rest[..at].rfind('\n').map_or(at, |i| i + 1);
        let (page, tail) = rest.split_at(at);
        pages.push(page);
        rest = tail;
    }
    pages.push(rest);
    pages
}

struct Document {
    pages: usize,
    pending: bool,
}

pub struct Content {
    store: Store,
    documents: Mutex<HashMap<u64, Document>>,
    images: Mutex<HashMap<String, Zeroizing<Vec<u8>>>>,
}

fn key(id: u64, page: usize) -> String {
    format!("{id}:{page}")
}

impl Content {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            store: Store::new()?,
            documents: Mutex::default(),
            images: Mutex::default(),
        })
    }

    pub fn page_count(&self, id: u64) -> Option<usize> {
        locked(&self.documents).get(&id).map(|d| d.pages)
    }

    /// Guarda o texto, já cifrado, e devolve o número de páginas.
    pub fn load(&self, id: u64, text: &str) -> Result<usize, Error> {
        self.close(id);
        let pages = split_pages(text);
        for (number, page) in pages.iter().enumerate() {
            self.store.set(&key(id, number), page.as_bytes())?;
        }
        let document = Document {
            pages: pages.len(),
            pending: false,
        };
        locked(&self.documents).insert(id, document);
        Ok(pages.len())
    }

    pub fn page(&self, id: u64, number: usize) -> Option<Zeroizing<Vec<u8>>> {
        self.store.get(&key(id, number))
    }

    pub fn set_page(&self, id: u64, number: usize, text: &[u8]) -> Result<(), Error> {
        let mut documents = locked(&self.documents);
        let document = documents
            .get_mut(&id)
            .filter(|d| number < d.pages)
            .ok_or_else(|| Error("a página não está aberta".into()))?;
        self.store.set(&key(id, number), text)?;
        document.pending = true;
        Ok(())
    }

    /// O texto inteiro, para gravar no cofre.
    pub fn join(&self, id: u64) -> Result<Zeroizing<Vec<u8>>, Error> {
        let gone = || Error("o texto não está aberto".into());
        let count = self.page_count(id).ok_or_else(gone)?;
        let pages = (0..count)
            .map(|n| self.page(id, n).ok_or_else(gone))
            .collect::<Result<Vec<_>, _>>()?;
        // Alocado de uma vez: crescer deixaria cópias pelo caminho.
        let mut all = Zeroizing::new(Vec::with_capacity(pages.iter().map(|p| p.len()).sum()));
        for page in &pages {
            all.extend_from_slice(page);
        }
        if all.len() > MAX_TEXT {
            return Err(Error("o texto passou do limite de 5 MiB".into()));
        }
        Ok(all)
    }

    pub fn saved(&self, id: u64) {
        if let Some(document) = locked(&self.documents).get_mut(&id) {
            document.pending = false;
        }
    }

    /// Alterados e ainda não gravados.
    pub fn pending(&self) -> Vec<u64> {
        let documents = locked(&self.documents);
        documents
            .iter()
            .filter(|(_, d)| d.pending)
            .map(|(&id, _)| id)
            .collect()
    }

    pub fn close(&self, id: u64) {
        if let Some(document) = locked(&self.documents).remove(&id) {
            for number in 0..document.pages {
                self.store.remove(&key(id, number));
            }
        }
    }

    pub fn clear(&self) {
        locked(&self.documents).clear();
        locked(&self.images).clear();
        self.store.clear();
    }

    /// Confere tipo e tamanho e deixa a imagem pronta para a interface buscar.
    /// `None` quando os bytes não são de uma imagem.
    pub fn offer_image(&self, name: String, data: Zeroizing<Vec<u8>>) -> Result<bool, Error> {
        let Ok(format) = image::guess_format(&data) else {
            return Ok(false);
        };
        let bad = |_| Error("imagem ilegível ou formato sem suporte".into());
        let (width, height) = image::ImageReader::with_format(io::Cursor::new(&data[..]), format)
            .into_dimensions()
            .map_err(bad)?;
        // Poucos KB podem declarar uma imagem de gigabytes.
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err(Error("imagem grande demais para exibir".into()));
        }
        let mut images = locked(&self.images);
        images.clear();
        images.insert(name, data);
        Ok(true)
    }

    /// Cada imagem é entregue uma vez: a interface guarda a própria cópia.
    fn take_image(&self, name: &str) -> Option<Vec<u8>> {
        let mut data = locked(&self.images).remove(name)?;
        Some(std::mem::take(&mut *data))
    }
}

/// Os arquivos do app, mais as imagens em memória sob `mem:`.
#[derive(Clone)]
pub struct MemoryAssets {
    pub files: Arc<dyn AssetSource>,
    pub content: Arc<Content>,
}

impl std::fmt::Debug for MemoryAssets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryAssets")
    }
}

impl AssetSource for MemoryAssets {
    fn read_bytes(&self, path: &str) -> io::Result<Cow<'static, [u8]>> {
        if !path.starts_with("mem:") {
            return self.files.read_bytes(path);
        }
        self.content
            .take_image(path)
            .map(Cow::Owned)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn read_to_string(&self, path: &str) -> io::Result<Cow<'static, str>> {
        self.files.read_to_string(path)
    }

    fn exists(&self, path: &str) -> bool {
        self.files.exists(path)
    }

    fn list(&self, dir: &str) -> Vec<String> {
        self.files.list(dir)
    }

    fn modified(&self, path: &str) -> Option<glacier_ui::iced::time::SystemTime> {
        self.files.modified(path)
    }

    fn supports_reload(&self) -> bool {
        self.files.supports_reload()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_join_back_to_the_original() {
        for text in [
            String::new(),
            "curto\r\n".into(),
            "linha com acentuação\n".repeat(20_000),
            "é".repeat(PAGE), // uma linha só, maior que a página
        ] {
            let content = Content::new().unwrap();
            let count = content.load(1, &text).unwrap();
            assert!((0..count).all(|n| content.page(1, n).unwrap().len() <= PAGE));
            assert_eq!(&content.join(1).unwrap()[..], text.as_bytes());
        }
    }

    #[test]
    fn an_image_is_handed_out_once_and_text_is_not_an_image() {
        let content = Content::new().unwrap();
        let text = Zeroizing::new(b"nada".to_vec());
        assert!(!content.offer_image("mem:1".into(), text).unwrap());
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert!(
            content
                .offer_image("mem:2".into(), Zeroizing::new(png.clone()))
                .unwrap()
        );
        assert_eq!(content.take_image("mem:2"), Some(png));
        assert_eq!(content.take_image("mem:2"), None);
    }
}
