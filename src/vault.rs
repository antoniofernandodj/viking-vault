//! O formato do cofre: um único arquivo com uma árvore de diretórios cifrada.
//!
//! ```text
//! 0      cabeçalho: magia, parâmetros do Argon2id, salt, chave mestra cifrada
//! 4096   superbloco A  ┐ apontam para o índice vigente; são escritos
//! 4224   superbloco B  ┘ alternadamente, então um sempre sobrevive a uma queda
//! 6144   segunda cópia do cabeçalho, em outro setor do disco
//! 8192   dados: blocos de arquivo e índices, sempre acrescentados ao fim
//! ```
//!
//! Tudo depois do cabeçalho é XChaCha20-Poly1305. A chave mestra é aleatória e
//! fica cifrada por uma chave derivada da senha (e do arquivo-chave, se houver).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"COFRE\0\0\x01";
const HEADER_LEN: usize = 125;
const HEADER_AAD: usize = 53;
const HEADER_COPY_AT: u64 = 6144;
const SUPER_AT: u64 = 4096;
const SUPER_SLOT: u64 = 128;
const SUPER_LEN: usize = 24 + 24 + 16;
const DATA_AT: u64 = 8192;
const CHUNK: usize = 1 << 20;
const NONCE: usize = 24;
const OVERHEAD: u64 = 24 + 16;
const MAX_INDEX: u64 = 1 << 30;

pub const ROOT: u64 = 0;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error(format!("erro de disco: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn fail<T>(msg: &str) -> Result<T> {
    Err(Error(msg.to_string()))
}

/// Custo do Argon2id. É o que encarece cada tentativa de adivinhar a senha.
#[derive(Clone, Copy, Debug)]
pub struct Cost {
    pub memory_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl Default for Cost {
    fn default() -> Self {
        Self {
            memory_kib: 1 << 20,
            passes: 4,
            lanes: 4,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Block {
    offset: u64,
    len: u32,
}

#[derive(Clone, Serialize, Deserialize)]
enum Kind {
    Dir(BTreeMap<String, u64>),
    File {
        size: u64,
        uid: [u8; 16],
        blocks: Vec<Block>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Node {
    parent: u64,
    name: String,
    modified: u64,
    kind: Kind,
}

#[derive(Clone, Serialize, Deserialize)]
struct Index {
    next_id: u64,
    nodes: HashMap<u64, Node>,
    /// Permissões Unix por item. Vão num anexo depois do índice, para que
    /// cofres gravados sem ele continuem abrindo.
    #[serde(skip)]
    modes: HashMap<u64, u32>,
}

/// O que a interface precisa saber de um item.
pub struct Entry {
    pub id: u64,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
}

#[derive(Default, Debug)]
pub struct Report {
    pub files: u64,
    pub skipped: Vec<String>,
}

pub struct Vault {
    file: File,
    path: PathBuf,
    header: [u8; HEADER_LEN],
    key: Zeroizing<[u8; 32]>,
    index: Index,
    seq: u64,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| Error(format!("sem fonte de aleatoriedade: {e}")))?;
    Ok(out)
}

pub(crate) fn seal(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<NONCE>()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let sealed = cipher
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad })
        .map_err(|_| Error("falha ao cifrar".into()))?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub(crate) fn unseal(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if data.len() < NONCE {
        return fail("dados truncados");
    }
    let (nonce, sealed) = data.split_at(NONCE);
    XChaCha20Poly1305::new(key.into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad })
        .map(Zeroizing::new)
        .map_err(|_| Error("dados corrompidos ou adulterados".into()))
}

fn derive(
    password: &[u8],
    keyfile: Option<&[u8; 32]>,
    salt: &[u8],
    cost: Cost,
) -> Result<Zeroizing<[u8; 32]>> {
    // Os limites impedem que um cabeçalho adulterado peça toda a RAM da máquina.
    if cost.memory_kib > 4 << 20 || cost.passes > 64 || cost.lanes > 64 {
        return fail("parâmetros de derivação fora do limite");
    }
    let bad = |e: argon2::Error| Error(format!("derivação da chave falhou: {e}"));
    let params = Params::new(cost.memory_kib, cost.passes, cost.lanes, Some(32)).map_err(bad)?;
    let argon = match keyfile {
        Some(secret) => {
            Argon2::new_with_secret(secret, Algorithm::Argon2id, Version::V0x13, params)
                .map_err(bad)?
        }
        None => Argon2::new(Algorithm::Argon2id, Version::V0x13, params),
    };
    let mut out = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(password, salt, out.as_mut())
        .map_err(bad)?;
    Ok(out)
}

/// Resume um arquivo-chave (qualquer arquivo de até 1 MiB) em 32 bytes.
pub fn read_keyfile(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    let mut data = Zeroizing::new(Vec::new());
    File::open(path)?
        .take(CHUNK as u64 + 1)
        .read_to_end(&mut data)?;
    if data.is_empty() || data.len() > CHUNK {
        return fail("o arquivo-chave precisa ter entre 1 byte e 1 MiB");
    }
    Ok(Zeroizing::new(*blake3::hash(&data).as_bytes()))
}

/// Cria um arquivo-chave de 64 bytes aleatórios. Não sobrescreve.
pub fn generate_keyfile(path: &Path) -> Result<()> {
    let data = Zeroizing::new(random::<64>()?);
    let mut file = create_private(path)?;
    file.write_all(data.as_ref())?;
    file.sync_all()?;
    Ok(())
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => {
            Error(format!("{} já existe; escolha outro nome", path.display()))
        }
        _ => e.into(),
    })
}

fn lock(file: &File) -> Result<()> {
    file.try_lock()
        .map_err(|_| Error("o cofre já está aberto em outro processo".into()))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn mode_of(meta: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777);
    #[cfg(not(unix))]
    None
}

/// Só os bits `rwx`: `setuid` e afins nunca saem do cofre.
fn restore_metadata(file: &File, modified: u64, mode: Option<&u32>) -> Result<()> {
    if let Some(time) = UNIX_EPOCH.checked_add(std::time::Duration::from_secs(modified)) {
        file.set_modified(time)?;
    }
    #[cfg(unix)]
    if let Some(&mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// `nome (2).ext`, `nome (3).ext`… até `taken` responder que está livre.
fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (2u64..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_default()
}

fn read_at(file: &File, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut f = file;
    f.seek(SeekFrom::Start(offset))?;
    let mut out = vec![0u8; len];
    f.read_exact(&mut out)?;
    Ok(out)
}

fn append(file: &File, data: &[u8]) -> Result<Block> {
    let mut f = file;
    let offset = f.seek(SeekFrom::End(0))?.max(DATA_AT);
    f.seek(SeekFrom::Start(offset))?;
    f.write_all(data)?;
    Ok(Block {
        offset,
        len: data.len() as u32,
    })
}

fn block_aad(uid: &[u8; 16], number: u64) -> [u8; 29] {
    let mut aad = [0u8; 29];
    aad[..5].copy_from_slice(b"bloco");
    aad[5..21].copy_from_slice(uid);
    aad[21..].copy_from_slice(&number.to_le_bytes());
    aad
}

fn super_aad(slot: u64) -> [u8; 6] {
    [b's', b'u', b'p', b'e', b'r', slot as u8]
}

fn encode_index(index: &Index) -> Result<Zeroizing<Vec<u8>>> {
    let bad = |e: postcard::Error| Error(format!("índice: {e}"));
    let mut plain = Zeroizing::new(postcard::to_stdvec(index).map_err(bad)?);
    plain.extend(postcard::to_stdvec(&index.modes).map_err(bad)?);
    Ok(plain)
}

fn decode_index(plain: &[u8]) -> Result<Index> {
    let bad = |e: postcard::Error| Error(format!("índice ilegível: {e}"));
    let (mut index, rest): (Index, _) = postcard::take_from_bytes(plain).map_err(bad)?;
    if !rest.is_empty() {
        index.modes = postcard::from_bytes(rest).map_err(bad)?;
    }
    Ok(index)
}

/// Grava o índice no fim do arquivo e só então aponta um superbloco para ele.
fn write_index(file: &File, key: &[u8; 32], index: &Index, seq: u64) -> Result<()> {
    let plain = encode_index(index)?;
    let sealed = seal(key, b"indice", &plain)?;
    if sealed.len() as u64 > MAX_INDEX {
        return fail("índice grande demais");
    }
    let at = append(file, &sealed)?;
    file.sync_data()?;

    let slot = seq % 2;
    let mut pointer = Vec::with_capacity(24);
    pointer.extend_from_slice(&seq.to_le_bytes());
    pointer.extend_from_slice(&at.offset.to_le_bytes());
    pointer.extend_from_slice(&(sealed.len() as u64).to_le_bytes());
    let mut f = file;
    f.seek(SeekFrom::Start(SUPER_AT + slot * SUPER_SLOT))?;
    f.write_all(&seal(key, &super_aad(slot), &pointer)?)?;
    file.sync_data()?;
    Ok(())
}

fn load_index(file: &File, key: &[u8; 32]) -> Result<(Index, u64)> {
    let mut pointers = Vec::new();
    for slot in 0..2 {
        let Ok(raw) = read_at(file, SUPER_AT + slot * SUPER_SLOT, SUPER_LEN) else {
            continue;
        };
        let Ok(p) = unseal(key, &super_aad(slot), &raw) else {
            continue;
        };
        let word = |i: usize| u64::from_le_bytes(p[i * 8..i * 8 + 8].try_into().unwrap());
        pointers.push((word(0), word(1), word(2)));
    }
    pointers.sort_unstable_by(|a, b| b.cmp(a));
    for (seq, offset, len) in pointers {
        if len > MAX_INDEX {
            continue;
        }
        let Ok(raw) = read_at(file, offset, len as usize) else {
            continue;
        };
        let Ok(plain) = unseal(key, b"indice", &raw) else {
            continue;
        };
        let index = decode_index(&plain)?;
        check_tree(&index)?;
        return Ok((index, seq));
    }
    fail("nenhum índice íntegro: o cofre está corrompido")
}

/// Um cofre recebido de terceiros pode trazer nomes como `..` ou ciclos.
fn check_tree(index: &Index) -> Result<()> {
    let bad = || Error("árvore inválida no índice".into());
    let mut seen = HashSet::from([ROOT]);
    let mut queue = vec![ROOT];
    while let Some(id) = queue.pop() {
        let node = index.nodes.get(&id).ok_or_else(bad)?;
        let Kind::Dir(children) = &node.kind else {
            continue;
        };
        for (name, &child) in children {
            let c = index.nodes.get(&child).ok_or_else(bad)?;
            if !valid_name(name) || c.name != *name || c.parent != id || !seen.insert(child) {
                return Err(bad());
            }
            queue.push(child);
        }
    }
    if seen.len() != index.nodes.len() || !matches!(index.nodes[&ROOT].kind, Kind::Dir(_)) {
        return Err(bad());
    }
    Ok(())
}

fn build_header(
    password: &[u8],
    keyfile: Option<&[u8; 32]>,
    cost: Cost,
    master: &[u8; 32],
) -> Result<[u8; HEADER_LEN]> {
    let mut header = [0u8; HEADER_LEN];
    header[..8].copy_from_slice(MAGIC);
    header[8..12].copy_from_slice(&cost.memory_kib.to_le_bytes());
    header[12..16].copy_from_slice(&cost.passes.to_le_bytes());
    header[16..20].copy_from_slice(&cost.lanes.to_le_bytes());
    header[20] = u8::from(keyfile.is_some());
    let salt = random::<32>()?;
    header[21..HEADER_AAD].copy_from_slice(&salt);
    let kek = derive(password, keyfile, &salt, cost)?;
    let wrapped = seal(&kek, &header[..HEADER_AAD], master)?;
    header[HEADER_AAD..].copy_from_slice(&wrapped);
    Ok(header)
}

fn write_headers(file: &File, header: &[u8; HEADER_LEN]) -> Result<()> {
    let mut f = file;
    for at in [0, HEADER_COPY_AT] {
        f.seek(SeekFrom::Start(at))?;
        f.write_all(header)?;
        // Uma cópia só é tocada depois de a outra estar no disco.
        file.sync_data()?;
    }
    Ok(())
}

/// As cópias do cabeçalho que ainda se parecem com um, sem repetição.
fn read_headers(file: &File) -> Result<Vec<[u8; HEADER_LEN]>> {
    let mut found: Vec<[u8; HEADER_LEN]> = Vec::new();
    for at in [0, HEADER_COPY_AT] {
        let Ok(raw) = read_at(file, at, HEADER_LEN) else {
            continue;
        };
        let Ok(header) = <[u8; HEADER_LEN]>::try_from(raw) else {
            continue;
        };
        if &header[..8] == MAGIC && !found.contains(&header) {
            found.push(header);
        }
    }
    if found.is_empty() {
        return fail("este arquivo não é um cofre");
    }
    Ok(found)
}

fn unwrap_master(
    header: &[u8; HEADER_LEN],
    password: &[u8],
    keyfile: Option<&[u8; 32]>,
) -> Result<Zeroizing<[u8; 32]>> {
    let num = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let cost = Cost {
        memory_kib: num(8),
        passes: num(12),
        lanes: num(16),
    };
    let kek = derive(password, keyfile, &header[21..HEADER_AAD], cost)?;
    let master = unseal(&kek, &header[..HEADER_AAD], &header[HEADER_AAD..])
        .map_err(|_| Error("senha ou arquivo-chave incorretos".into()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&master);
    Ok(key)
}

/// Faz o `rename` e a criação de arquivos sobreviverem a uma queda de energia.
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Ok(dir) = File::open(parent.unwrap_or(Path::new("."))) {
            let _ = dir.sync_all();
        }
    }
}

/// Apaga a sobra de uma reescrita interrompida. Só chame com o cofre travado.
fn discard_leftover(tmp: &Path) -> Result<()> {
    let Ok(file) = File::open(tmp) else {
        return Ok(());
    };
    let mut start = Vec::new();
    file.take(MAGIC.len() as u64).read_to_end(&mut start)?;
    // Vazio ou começando pela magia: é nosso. Outra coisa não se toca.
    if MAGIC.starts_with(&start) {
        std::fs::remove_file(tmp)?;
    }
    Ok(())
}

impl Index {
    fn empty() -> Self {
        let root = Node {
            parent: ROOT,
            name: String::new(),
            modified: now(),
            kind: Kind::Dir(BTreeMap::new()),
        };
        Self {
            next_id: 1,
            nodes: HashMap::from([(ROOT, root)]),
            modes: HashMap::new(),
        }
    }

    fn children(&self, id: u64) -> Result<&BTreeMap<String, u64>> {
        match self.nodes.get(&id).map(|n| &n.kind) {
            Some(Kind::Dir(c)) => Ok(c),
            _ => fail("a pasta não existe"),
        }
    }

    fn insert(&mut self, parent: u64, name: &str, modified: u64, kind: Kind) -> Result<u64> {
        if !valid_name(name) {
            return fail("nome inválido");
        }
        if self.children(parent)?.contains_key(name) {
            return fail("já existe um item com esse nome");
        }
        let id = self.next_id;
        self.next_id += 1;
        if let Some(Kind::Dir(c)) = self.nodes.get_mut(&parent).map(|n| &mut n.kind) {
            c.insert(name.to_string(), id);
        }
        self.nodes.insert(
            id,
            Node {
                parent,
                name: name.to_string(),
                modified,
                kind,
            },
        );
        Ok(id)
    }

    fn detach(&mut self, id: u64) -> Result<Node> {
        if id == ROOT {
            return fail("a raiz não pode ser alterada");
        }
        let node = self
            .nodes
            .get(&id)
            .cloned()
            .ok_or_else(|| Error("o item não existe".into()))?;
        if let Some(Kind::Dir(c)) = self.nodes.get_mut(&node.parent).map(|n| &mut n.kind) {
            c.remove(&node.name);
        }
        Ok(node)
    }
}

impl Vault {
    pub fn create(
        path: &Path,
        password: &[u8],
        keyfile: Option<&[u8; 32]>,
        cost: Cost,
    ) -> Result<Self> {
        let key = Zeroizing::new(random::<32>()?);
        let header = build_header(password, keyfile, cost, &key)?;
        let file = create_private(path)?;
        lock(&file)?;
        file.set_len(DATA_AT)?;
        write_headers(&file, &header)?;
        let index = Index::empty();
        write_index(&file, &key, &index, 1)?;
        sync_parent(path);
        Ok(Self {
            file,
            path: path.to_path_buf(),
            header,
            key,
            index,
            seq: 1,
        })
    }

    /// Diz se o cofre foi criado com arquivo-chave, sem precisar da senha.
    pub fn needs_keyfile(path: &Path) -> Result<bool> {
        Ok(read_headers(&File::open(path)?)?[0][20] == 1)
    }

    pub fn open(path: &Path, password: &[u8], keyfile: Option<&[u8; 32]>) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        lock(&file)?;
        let mut failure = None;
        for header in read_headers(&file)? {
            match unwrap_master(&header, password, keyfile) {
                Ok(key) => {
                    let (index, seq) = load_index(&file, &key)?;
                    // Conserta a outra cópia, se estiver estragada.
                    write_headers(&file, &header)?;
                    return Ok(Self {
                        file,
                        path: path.to_path_buf(),
                        header,
                        key,
                        index,
                        seq,
                    });
                }
                Err(e) => failure = Some(e),
            }
        }
        Err(failure.unwrap_or_else(|| Error("este arquivo não é um cofre".into())))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn commit(&mut self, index: Index) -> Result<()> {
        write_index(&self.file, &self.key, &index, self.seq + 1)?;
        self.seq += 1;
        self.index = index;
        Ok(())
    }

    fn entry(&self, id: u64) -> Option<Entry> {
        let node = self.index.nodes.get(&id)?;
        let (is_dir, size) = match &node.kind {
            Kind::Dir(_) => (true, 0),
            Kind::File { size, .. } => (false, *size),
        };
        Some(Entry {
            id,
            name: node.name.clone(),
            is_dir,
            size,
            modified: node.modified,
        })
    }

    pub fn get(&self, id: u64) -> Option<Entry> {
        self.entry(id)
    }

    pub fn parent(&self, id: u64) -> u64 {
        self.index.nodes.get(&id).map_or(ROOT, |n| n.parent)
    }

    /// Conteúdo de uma pasta: pastas primeiro, depois arquivos, por nome.
    pub fn list(&self, dir: u64) -> Vec<Entry> {
        let Ok(children) = self.index.children(dir) else {
            return Vec::new();
        };
        let mut out: Vec<Entry> = children.values().filter_map(|&id| self.entry(id)).collect();
        out.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
        out
    }

    /// Caminho absoluto dentro do cofre.
    pub fn full_path(&self, mut id: u64) -> String {
        let mut parts = Vec::new();
        while id != ROOT {
            let Some(node) = self.index.nodes.get(&id) else {
                break;
            };
            parts.push(node.name.as_str());
            id = node.parent;
        }
        parts.reverse();
        format!("/{}", parts.join("/"))
    }

    /// Busca por trecho do nome em toda a árvore.
    pub fn search(&self, term: &str, limit: usize) -> Vec<Entry> {
        let term = term.to_lowercase();
        let mut out: Vec<Entry> = self
            .index
            .nodes
            .iter()
            .filter(|(id, n)| **id != ROOT && n.name.to_lowercase().contains(&term))
            .take(limit)
            .filter_map(|(&id, _)| self.entry(id))
            .collect();
        out.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
        out
    }

    pub fn mkdir(&mut self, parent: u64, name: &str) -> Result<u64> {
        let mut index = self.index.clone();
        let id = index.insert(parent, name, now(), Kind::Dir(BTreeMap::new()))?;
        self.commit(index)?;
        Ok(id)
    }

    pub fn rename(&mut self, id: u64, name: &str) -> Result<()> {
        let mut index = self.index.clone();
        let node = index.detach(id)?;
        if !valid_name(name) {
            return fail("nome inválido");
        }
        let Some(Kind::Dir(c)) = index.nodes.get_mut(&node.parent).map(|n| &mut n.kind) else {
            return fail("a pasta não existe");
        };
        if c.insert(name.to_string(), id).is_some() {
            return fail("já existe um item com esse nome");
        }
        if let Some(n) = index.nodes.get_mut(&id) {
            n.name = name.to_string();
        }
        self.commit(index)
    }

    /// Cria um arquivo vazio. Junto com [`Vault::write_file`], é o caminho
    /// para um texto que nunca existe em claro no disco.
    pub fn create_file(&mut self, parent: u64, name: &str) -> Result<u64> {
        let mut index = self.index.clone();
        let kind = Kind::File {
            size: 0,
            uid: random::<16>()?,
            blocks: Vec::new(),
        };
        let id = index.insert(parent, name, now(), kind)?;
        self.commit(index)?;
        Ok(id)
    }

    /// Substitui o conteúdo de um arquivo direto da memória: só o texto cifrado
    /// chega ao disco. A versão anterior continua (cifrada) até o `compact`.
    pub fn write_file(&mut self, id: u64, data: &[u8]) -> Result<()> {
        let kind = self.write_blocks(data)??;
        let mut index = self.index.clone();
        let node = index
            .nodes
            .get_mut(&id)
            .filter(|n| matches!(n.kind, Kind::File { .. }))
            .ok_or_else(|| Error("o arquivo não existe".into()))?;
        node.kind = kind;
        node.modified = now();
        self.commit(index)
    }

    /// Leva o item para outra pasta.
    pub fn move_item(&mut self, id: u64, destination: u64) -> Result<()> {
        let mut index = self.index.clone();
        index.children(destination)?;
        // Uma pasta não pode ir para dentro de si mesma: viraria um ciclo.
        let mut at = destination;
        while at != ROOT {
            if at == id {
                return fail("não dá para mover uma pasta para dentro dela mesma");
            }
            at = index.nodes.get(&at).map_or(ROOT, |n| n.parent);
        }
        let node = index.detach(id)?;
        let Some(Kind::Dir(c)) = index.nodes.get_mut(&destination).map(|n| &mut n.kind) else {
            return fail("a pasta não existe");
        };
        if c.insert(node.name, id).is_some() {
            return fail("já existe um item com esse nome no destino");
        }
        if let Some(n) = index.nodes.get_mut(&id) {
            n.parent = destination;
        }
        self.commit(index)
    }

    /// Tira o item (e o que houver dentro) do índice. O espaço só volta com
    /// [`Vault::compact`].
    pub fn remove(&mut self, id: u64) -> Result<()> {
        let mut index = self.index.clone();
        index.detach(id)?;
        let mut queue = vec![id];
        while let Some(id) = queue.pop() {
            index.modes.remove(&id);
            if let Some(Node {
                kind: Kind::Dir(c), ..
            }) = index.nodes.remove(&id)
            {
                queue.extend(c.values());
            }
        }
        self.commit(index)
    }

    /// Copia arquivos e pastas do disco para dentro de `parent`.
    pub fn import(
        &mut self,
        parent: u64,
        sources: &[PathBuf],
        progress: &mut dyn FnMut(&str),
    ) -> Result<Report> {
        let mut index = self.index.clone();
        index.children(parent)?;
        let own = self.path.canonicalize()?;
        let mut report = Report::default();
        let mut queue: Vec<(u64, PathBuf)> = sources.iter().map(|p| (parent, p.clone())).collect();

        while let Some((dir, source)) = queue.pop() {
            let shown = source.display().to_string();
            let meta = match source.symlink_metadata() {
                Ok(m) => m,
                Err(e) => {
                    report.skipped.push(format!("{shown}: {e}"));
                    continue;
                }
            };
            let Some(name) = source.file_name().and_then(|n| n.to_str()) else {
                report.skipped.push(format!("{shown}: nome não é UTF-8"));
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or_else(now, |d| d.as_secs());

            if meta.is_dir() {
                // Pasta que já existe é mesclada; arquivo homônimo não é.
                let existing = index.children(dir)?.get(name).copied();
                let id = match existing {
                    Some(id) if index.children(id).is_ok() => id,
                    _ => {
                        let name = unique_name(name, |n| {
                            index.children(dir).is_ok_and(|c| c.contains_key(n))
                        });
                        let id = index.insert(dir, &name, modified, Kind::Dir(BTreeMap::new()))?;
                        if let Some(mode) = mode_of(&meta) {
                            index.modes.insert(id, mode);
                        }
                        id
                    }
                };
                match std::fs::read_dir(&source) {
                    Ok(entries) => {
                        for entry in entries {
                            match entry {
                                Ok(e) => queue.push((id, e.path())),
                                Err(e) => report.skipped.push(format!("{shown}: {e}")),
                            }
                        }
                    }
                    Err(e) => report.skipped.push(format!("{shown}: {e}")),
                }
            } else if meta.is_file() {
                if source.canonicalize().is_ok_and(|c| c == own) {
                    report.skipped.push(format!("{shown}: é o próprio cofre"));
                    continue;
                }
                progress(name);
                let input = match File::open(&source) {
                    Ok(f) => f,
                    Err(e) => {
                        report.skipped.push(format!("{shown}: {e}"));
                        continue;
                    }
                };
                let kind = match self.write_blocks(input)? {
                    Ok(kind) => kind,
                    Err(e) => {
                        report.skipped.push(format!("{shown}: {e}"));
                        continue;
                    }
                };
                let name = unique_name(name, |n| {
                    index.children(dir).is_ok_and(|c| c.contains_key(n))
                });
                let id = index.insert(dir, &name, modified, kind)?;
                if let Some(mode) = mode_of(&meta) {
                    index.modes.insert(id, mode);
                }
                report.files += 1;
            } else {
                report
                    .skipped
                    .push(format!("{shown}: link simbólico ou arquivo especial"));
            }
        }
        self.commit(index)?;
        Ok(report)
    }

    /// Falha de leitura da origem volta no `Result` de dentro (o arquivo é
    /// pulado); falha ao gravar no cofre volta no de fora (tudo é cancelado).
    fn write_blocks(&self, mut input: impl Read) -> Result<io::Result<Kind>> {
        let uid = random::<16>()?;
        let mut blocks = Vec::new();
        let mut size = 0u64;
        let mut buffer = Zeroizing::new(Vec::with_capacity(CHUNK));
        loop {
            buffer.clear();
            if let Err(e) = (&mut input).take(CHUNK as u64).read_to_end(&mut buffer) {
                return Ok(Err(e));
            }
            if buffer.is_empty() {
                break;
            }
            let aad = block_aad(&uid, blocks.len() as u64);
            blocks.push(append(&self.file, &seal(&self.key, &aad, &buffer)?)?);
            size += buffer.len() as u64;
        }
        Ok(Ok(Kind::File { size, uid, blocks }))
    }

    fn read_block(&self, uid: &[u8; 16], number: u64, b: &Block) -> Result<Zeroizing<Vec<u8>>> {
        if b.len as u64 > CHUNK as u64 + OVERHEAD {
            return fail("bloco grande demais");
        }
        let raw = read_at(&self.file, b.offset, b.len as usize)?;
        unseal(&self.key, &block_aad(uid, number), &raw)
    }

    /// Os primeiros `limit` bytes de um arquivo, para a prévia.
    pub fn read_prefix(&self, id: u64, limit: usize) -> Result<Zeroizing<Vec<u8>>> {
        let Some(Kind::File { uid, blocks, .. }) = self.index.nodes.get(&id).map(|n| &n.kind)
        else {
            return fail("não é um arquivo");
        };
        let mut out = Zeroizing::new(Vec::new());
        for (number, block) in blocks.iter().enumerate() {
            if out.len() >= limit {
                break;
            }
            out.extend_from_slice(&self.read_block(uid, number as u64, block)?);
        }
        out.truncate(limit);
        Ok(out)
    }

    /// Decifra o item para dentro de `destination`, sem sobrescrever nada.
    pub fn export(
        &self,
        id: u64,
        destination: &Path,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Report> {
        let mut report = Report::default();
        let mut queue = vec![(id, destination.to_path_buf())];
        // Data e permissões das pastas só depois de preenchidas: gravar dentro
        // muda a data, e uma pasta sem escrita não aceitaria o conteúdo.
        let mut folders = Vec::new();
        while let Some((id, dir)) = queue.pop() {
            let node = self
                .index
                .nodes
                .get(&id)
                .ok_or_else(|| Error("o item não existe".into()))?;
            // A raiz não tem nome: exportá-la vira uma pasta com o nome do cofre.
            let name = if id == ROOT {
                self.path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("cofre")
            } else {
                &node.name
            };
            let target = dir.join(unique_name(name, |n| {
                dir.join(n).symlink_metadata().is_ok()
            }));
            match &node.kind {
                Kind::Dir(children) => {
                    std::fs::create_dir(&target)?;
                    folders.push((id, target.clone(), node.modified));
                    queue.extend(children.values().map(|&c| (c, target.clone())));
                }
                Kind::File { uid, blocks, .. } => {
                    progress(name);
                    let mut out = create_private(&target)?;
                    for (number, block) in blocks.iter().enumerate() {
                        let written = self
                            .read_block(uid, number as u64, block)
                            .and_then(|plain| Ok(out.write_all(&plain)?));
                        if let Err(e) = written {
                            let _ = std::fs::remove_file(&target);
                            return Err(e);
                        }
                    }
                    restore_metadata(&out, node.modified, self.index.modes.get(&id))?;
                    report.files += 1;
                }
            }
        }
        // De dentro para fora.
        for (id, path, modified) in folders.into_iter().rev() {
            restore_metadata(&File::open(path)?, modified, self.index.modes.get(&id))?;
        }
        Ok(report)
    }

    /// Reescreve o cofre só com o que está vivo. Os blocos vão ainda cifrados.
    pub fn compact(&mut self) -> Result<()> {
        self.rewrite(None)
    }

    /// Troca senha e arquivo-chave. A chave mestra também muda, e tudo é
    /// cifrado de novo: quem tinha a senha antiga não abre o arquivo novo.
    pub fn change_password(
        &mut self,
        password: &[u8],
        keyfile: Option<&[u8; 32]>,
        cost: Cost,
    ) -> Result<()> {
        let key = Zeroizing::new(random::<32>()?);
        let header = build_header(password, keyfile, cost, &key)?;
        self.rewrite(Some((header, key)))
    }

    /// Monta o cofre num arquivo ao lado, que substitui o atual por `rename`.
    fn rewrite(
        &mut self,
        credentials: Option<([u8; HEADER_LEN], Zeroizing<[u8; 32]>)>,
    ) -> Result<()> {
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        discard_leftover(&tmp)?;
        let out = create_private(&tmp)?;
        let rekey = credentials.is_some();
        let (header, key) = credentials.unwrap_or_else(|| (self.header, self.key.clone()));

        let result = (|| {
            lock(&out)?;
            out.set_len(DATA_AT)?;
            write_headers(&out, &header)?;
            let mut index = self.index.clone();
            for node in index.nodes.values_mut() {
                let Kind::File { uid, blocks, .. } = &mut node.kind else {
                    continue;
                };
                for (number, block) in blocks.iter_mut().enumerate() {
                    let data = if rekey {
                        let plain = self.read_block(uid, number as u64, block)?;
                        seal(&key, &block_aad(uid, number as u64), &plain)?
                    } else {
                        read_at(&self.file, block.offset, block.len as usize)?
                    };
                    *block = append(&out, &data)?;
                }
            }
            write_index(&out, &key, &index, 1)?;
            std::fs::rename(&tmp, &self.path)?;
            sync_parent(&self.path);
            Ok::<_, Error>(index)
        })();

        match result {
            Ok(index) => {
                self.file = out;
                self.header = header;
                self.key = key;
                self.index = index;
                self.seq = 1;
                Ok(())
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHEAP: Cost = Cost {
        memory_kib: 64,
        passes: 1,
        lanes: 1,
    };

    fn sample(dir: &Path) -> PathBuf {
        let source = dir.join("projeto");
        std::fs::create_dir_all(source.join("sub pasta")).unwrap();
        std::fs::write(source.join("segredo.txt"), "conteudo-muito-secreto").unwrap();
        let big: Vec<u8> = (0..CHUNK * 2 + 17).map(|i| (i % 251) as u8).collect();
        std::fs::write(source.join("sub pasta/grande.bin"), big).unwrap();
        std::fs::write(source.join("sub pasta/vazio"), "").unwrap();
        source
    }

    #[test]
    fn round_trip_leaks_neither_names_nor_content() {
        let tmp = tempfile::tempdir().unwrap();
        let source = sample(tmp.path());
        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"senha", None, CHEAP).unwrap();
        let report = v
            .import(ROOT, std::slice::from_ref(&source), &mut |_| {})
            .unwrap();
        assert_eq!(report.files, 3);
        drop(v);

        let raw = std::fs::read(&path).unwrap();
        for needle in ["segredo", "conteudo-muito-secreto", "sub pasta", "projeto"] {
            assert!(!raw.windows(needle.len()).any(|w| w == needle.as_bytes()));
        }

        let v = Vault::open(&path, b"senha", None).unwrap();
        let out = tmp.path().join("saida");
        std::fs::create_dir(&out).unwrap();
        v.export(ROOT, &out, &mut |_| {}).unwrap();
        for file in ["segredo.txt", "sub pasta/grande.bin", "sub pasta/vazio"] {
            assert_eq!(
                std::fs::read(source.join(file)).unwrap(),
                std::fs::read(out.join("a/projeto").join(file)).unwrap()
            );
        }
    }

    #[test]
    fn wrong_password_keyfile_and_tampering_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        let key = [7u8; 32];
        drop(Vault::create(&path, b"senha", Some(&key), CHEAP).unwrap());
        assert!(Vault::needs_keyfile(&path).unwrap());
        assert!(Vault::open(&path, b"outra", Some(&key)).is_err());
        assert!(Vault::open(&path, b"senha", None).is_err());
        assert!(Vault::open(&path, b"senha", Some(&[8u8; 32])).is_err());
        assert!(Vault::open(&path, b"senha", Some(&key)).is_ok());

        let mut raw = std::fs::read(&path).unwrap();
        raw[40] ^= 1; // um bit do salt, nas duas cópias
        raw[HEADER_COPY_AT as usize + 40] ^= 1;
        std::fs::write(&path, raw).unwrap();
        assert!(Vault::open(&path, b"senha", Some(&key)).is_err());
    }

    #[test]
    fn a_torn_superblock_falls_back_to_the_previous_index() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap(); // seq 1, slot 1
        v.mkdir(ROOT, "um").unwrap(); // seq 2, slot 0
        v.mkdir(ROOT, "dois").unwrap(); // seq 3, slot 1
        drop(v);
        let mut raw = std::fs::read(&path).unwrap();
        raw[(SUPER_AT + SUPER_SLOT) as usize + 30] ^= 1;
        std::fs::write(&path, raw).unwrap();
        let v = Vault::open(&path, b"s", None).unwrap();
        let names: Vec<_> = v.list(ROOT).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["um"]);
    }

    #[test]
    fn remove_rename_and_compact() {
        let tmp = tempfile::tempdir().unwrap();
        let source = sample(tmp.path());
        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap();
        v.import(ROOT, std::slice::from_ref(&source), &mut |_| {})
            .unwrap();
        v.import(ROOT, &[source.join("segredo.txt")], &mut |_| {})
            .unwrap();
        v.import(ROOT, &[source.join("segredo.txt")], &mut |_| {})
            .unwrap();
        let names: Vec<_> = v.list(ROOT).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["projeto", "segredo (2).txt", "segredo.txt"]);

        let folder = v.list(ROOT)[0].id;
        assert!(v.rename(folder, "segredo.txt").is_err());
        assert!(v.rename(folder, "..").is_err());
        assert!(v.mkdir(ROOT, "a/b").is_err());
        v.rename(folder, "novo").unwrap();
        let before = std::fs::metadata(&path).unwrap().len();
        v.remove(folder).unwrap();
        v.compact().unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() < before / 100);
        drop(v);

        let v = Vault::open(&path, b"s", None).unwrap();
        assert_eq!(v.list(ROOT).len(), 2);
        let id = v.list(ROOT)[0].id;
        assert_eq!(&v.read_prefix(id, 8).unwrap()[..], b"conteudo");
    }

    #[test]
    fn a_damaged_header_is_recovered_from_the_copy_and_repaired() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        drop(Vault::create(&path, b"s", None, CHEAP).unwrap());
        let good = std::fs::read(&path).unwrap();
        for at in [0, HEADER_COPY_AT as usize] {
            let mut raw = good.clone();
            raw[at..at + HEADER_LEN].fill(0);
            std::fs::write(&path, raw).unwrap();
            drop(Vault::open(&path, b"s", None).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), good);
        }
    }

    #[test]
    fn moving_respects_the_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap();
        let a = v.mkdir(ROOT, "a").unwrap();
        let b = v.mkdir(a, "b").unwrap();
        assert!(v.move_item(a, b).is_err());
        assert!(v.move_item(a, a).is_err());
        assert!(v.move_item(ROOT, a).is_err());
        v.mkdir(ROOT, "b").unwrap();
        assert!(v.move_item(b, ROOT).is_err()); // nome repetido no destino
        let c = v.mkdir(ROOT, "c").unwrap();
        v.move_item(b, c).unwrap();
        drop(v);
        let v = Vault::open(&path, b"s", None).unwrap();
        assert_eq!(v.full_path(b), "/c/b");
    }

    #[test]
    fn changing_the_password_reencrypts_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let source = sample(tmp.path());
        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"velha", None, CHEAP).unwrap();
        v.import(ROOT, &[source.join("segredo.txt")], &mut |_| {})
            .unwrap();
        let id = v.list(ROOT)[0].id;
        let old_key = *v.key;
        v.change_password(b"nova", Some(&[1u8; 32]), CHEAP).unwrap();
        assert_ne!(*v.key, old_key);
        drop(v);
        assert!(Vault::open(&path, b"velha", None).is_err());
        let v = Vault::open(&path, b"nova", Some(&[1u8; 32])).unwrap();
        assert_eq!(&v.read_prefix(id, 8).unwrap()[..], b"conteudo");
    }

    #[test]
    fn an_interrupted_rewrite_does_not_block_the_next_one() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        let leftover = tmp.path().join("a.cofre.tmp");
        let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap();
        std::fs::write(&leftover, MAGIC).unwrap();
        v.compact().unwrap();
        assert!(!leftover.exists());
        // Um arquivo alheio com o mesmo nome é preservado.
        std::fs::write(&leftover, "minhas anotações").unwrap();
        assert!(v.compact().is_err());
        assert!(leftover.exists());
    }

    #[cfg(unix)]
    #[test]
    fn export_restores_dates_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("bin");
        std::fs::create_dir(&folder).unwrap();
        let script = folder.join("rodar.sh");
        std::fs::write(&script, "#!/bin/sh").unwrap();
        let when = UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for (path, mode) in [(&script, 0o4751), (&folder, 0o750)] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            File::open(path).unwrap().set_modified(when).unwrap();
        }

        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap();
        v.import(ROOT, std::slice::from_ref(&folder), &mut |_| {})
            .unwrap();
        v.compact().unwrap();
        drop(v);
        let v = Vault::open(&path, b"s", None).unwrap();
        let out = tmp.path().join("saida");
        std::fs::create_dir(&out).unwrap();
        v.export(v.list(ROOT)[0].id, &out, &mut |_| {}).unwrap();

        for (name, mode) in [("bin/rodar.sh", 0o751), ("bin", 0o750)] {
            let meta = std::fs::metadata(out.join(name)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o7777, mode, "{name}");
            assert_eq!(meta.modified().unwrap(), when, "{name}");
        }
    }

    #[test]
    fn an_index_without_the_permissions_annex_still_loads() {
        let old = postcard::to_stdvec(&Index::empty()).unwrap();
        let index = decode_index(&old).unwrap();
        assert!(index.modes.is_empty() && index.nodes.contains_key(&ROOT));
    }

    #[test]
    fn a_source_that_fails_midway_is_reported_not_fatal() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("setor ilegível"))
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let v = Vault::create(&tmp.path().join("a.cofre"), b"s", None, CHEAP).unwrap();
        let half = io::Cursor::new(vec![1u8; CHUNK]).chain(Broken);
        assert!(v.write_blocks(half).unwrap().is_err());
    }

    #[test]
    fn a_text_is_created_and_edited_without_touching_the_disk_in_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        let mut v = Vault::create(&path, b"s", None, CHEAP).unwrap();
        let id = v.create_file(ROOT, "nota.txt").unwrap();
        v.write_file(id, b"primeira-versao-secreta").unwrap();
        v.write_file(id, b"segunda-versao-secreta").unwrap();
        assert!(v.write_file(ROOT, b"x").is_err());
        drop(v);
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(14).any(|w| w == b"versao-secreta"));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        let v = Vault::open(&path, b"s", None).unwrap();
        assert_eq!(
            &v.read_prefix(id, 99).unwrap()[..],
            b"segunda-versao-secreta"
        );
    }

    #[test]
    fn a_second_open_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        let _v = Vault::create(&path, b"s", None, CHEAP).unwrap();
        assert!(Vault::open(&path, b"s", None).is_err());
    }
}

#[cfg(test)]
mod timing {
    use super::*;

    /// `cargo test --release custo -- --ignored --nocapture`
    #[test]
    #[ignore = "usa 1 GiB de RAM; serve para medir o custo real da abertura"]
    fn custo_de_abrir() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.cofre");
        drop(Vault::create(&path, b"senha", None, Cost::default()).unwrap());
        let start = std::time::Instant::now();
        Vault::open(&path, b"senha", None).unwrap();
        println!("abrir: {:?}", start.elapsed());
    }
}
