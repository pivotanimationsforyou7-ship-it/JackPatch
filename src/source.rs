//! Patch sources: folder trees (ISO, disk folder, ZIP, local folder) and edited install files.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::bail;
use crate::classfile;
use crate::err::{PatchError, Result};
use crate::iso::IsoTree;
use crate::recipe::{abspath, find_child, is_abs_path, rel_join, Patch};

#[derive(Clone, Debug)]
pub enum EntrySource {
    Iso { extents: Vec<(u64, u64)> },
    Path(PathBuf),
    Zip { index: usize },
    Bytes(Arc<Vec<u8>>),
}

#[derive(Clone, Debug)]
pub struct TreeEntry {
    pub parts: Vec<String>,
    pub size: u64,
    pub source: EntrySource,
}

pub trait Tree {
    fn files(&self) -> &[TreeEntry];
    fn sha256(&mut self, e: &TreeEntry) -> Result<String>;
    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()>;
    fn describe(&self) -> String;
    fn close(&mut self) {}
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn sha256_reader(mut r: impl Read) -> Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn sha256_path(p: &Path) -> Result<String> {
    let f = File::open(p).map_err(|e| PatchError(format!("cannot open {}: {e}", p.display())))?;
    sha256_reader(f)
}

fn copy_path_to(p: &Path, out: &mut dyn Write) -> Result<()> {
    let mut f = File::open(p).map_err(|e| PatchError(format!("cannot open {}: {e}", p.display())))?;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
    }
    Ok(())
}

// ------------------------------------------------------------------ folder tree

pub struct FolderTree {
    pub root: PathBuf,
    pub files: Vec<TreeEntry>,
}

fn walk_dir(dir: &Path, prefix: &mut Vec<String>, files: &mut Vec<TreeEntry>) -> Result<()> {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return Ok(()),
    };
    let mut dirs: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for ent in rd.flatten() {
        let ft = match ent.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        let name = ent.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            dirs.push(name);
        } else if ft.is_file() || ent.path().is_file() {
            names.push(name);
        }
    }
    names.sort();
    dirs.sort();
    for n in names {
        let full = dir.join(&n);
        let size = fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
        let mut parts = prefix.clone();
        parts.push(n);
        files.push(TreeEntry {
            parts,
            size,
            source: EntrySource::Path(full),
        });
    }
    for d in dirs {
        prefix.push(d.clone());
        walk_dir(&dir.join(&d), prefix, files)?;
        prefix.pop();
    }
    Ok(())
}

impl FolderTree {
    pub fn new(root: &Path) -> Result<FolderTree> {
        let mut files = Vec::new();
        walk_dir(root, &mut Vec::new(), &mut files)?;
        if files.is_empty() {
            bail!("source folder is empty: {}", root.display());
        }
        Ok(FolderTree {
            root: root.to_path_buf(),
            files,
        })
    }
}

impl Tree for FolderTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        match &e.source {
            EntrySource::Path(p) => sha256_path(p),
            _ => bail!("not a folder entry"),
        }
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        match &e.source {
            EntrySource::Path(p) => copy_path_to(p, out),
            _ => bail!("not a folder entry"),
        }
    }

    fn describe(&self) -> String {
        format!("folder {}", self.root.display())
    }
}

/// `*` and `?` wildcards, like fnmatch.fnmatchcase (other characters are literal).
pub fn glob_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = name.chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub struct FilteredTree {
    inner: Box<dyn Tree>,
    files: Vec<TreeEntry>,
}

impl FilteredTree {
    pub fn new(tree: Box<dyn Tree>, include: Option<&[String]>, exclude: Option<&[String]>) -> Result<FilteredTree> {
        let files: Vec<TreeEntry> = tree
            .files()
            .iter()
            .filter(|e| Self::keep(e, include, exclude))
            .cloned()
            .collect();
        if files.is_empty() {
            let desc = tree.describe();
            let mut tree = tree;
            tree.close();
            bail!("no files left after include/exclude: {desc}");
        }
        Ok(FilteredTree { inner: tree, files })
    }

    fn keep(entry: &TreeEntry, include: Option<&[String]>, exclude: Option<&[String]>) -> bool {
        let rel = entry.parts.join("/").to_lowercase();
        let matches = |names: Option<&[String]>| -> bool {
            for pat in names.unwrap_or(&[]) {
                let pat = pat.replace('\\', "/");
                let pat = pat.trim_matches('/').to_lowercase();
                if glob_match(&pat, &rel) || rel == pat || rel.starts_with(&format!("{pat}/")) {
                    return true;
                }
            }
            false
        };
        if include.map(|v| !v.is_empty()).unwrap_or(false) && !matches(include) {
            return false;
        }
        !matches(exclude)
    }
}

impl Tree for FilteredTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        self.inner.sha256(e)
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        self.inner.copy_to(e, out)
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn close(&mut self) {
        self.inner.close()
    }
}

/// A folder next to JackPatch that holds patch files (for example "files").
pub struct LocalTree {
    root: PathBuf,
    files: Vec<TreeEntry>,
}

impl LocalTree {
    pub fn new(root: &Path, exclude: Option<&[String]>, include: Option<&[String]>) -> Result<LocalTree> {
        let ft = FolderTree::new(root)?;
        let norm = |list: Option<&[String]>| -> Vec<String> {
            list.unwrap_or(&[])
                .iter()
                .map(|e| e.replace('\\', "/").trim_matches('/').to_lowercase())
                .collect()
        };
        let incl = norm(include);
        let excl = norm(exclude);
        let keep: Vec<TreeEntry> = ft
            .files
            .into_iter()
            .filter(|e| {
                let rel = e.parts.join("/").to_lowercase();
                if !incl.is_empty()
                    && !incl.iter().any(|x| rel == *x || rel.starts_with(&format!("{x}/")))
                {
                    return false;
                }
                !excl.iter().any(|x| rel == *x || rel.starts_with(&format!("{x}/")))
            })
            .collect();
        if keep.is_empty() {
            bail!("no files to copy from {}", root.display());
        }
        Ok(LocalTree {
            root: root.to_path_buf(),
            files: keep,
        })
    }
}

impl Tree for LocalTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        match &e.source {
            EntrySource::Path(p) => sha256_path(p),
            _ => bail!("not a folder entry"),
        }
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        match &e.source {
            EntrySource::Path(p) => copy_path_to(p, out),
            _ => bail!("not a folder entry"),
        }
    }

    fn describe(&self) -> String {
        format!("local folder {}", self.root.display())
    }
}

// ------------------------------------------------------------------ ZIP tree

pub struct ZipTree {
    pub label: String,
    zf: ZipArchive<File>,
    files: Vec<TreeEntry>,
    cleanup_dir: Option<PathBuf>,
}

impl ZipTree {
    pub fn new(
        zip_path: &Path,
        exclude: Option<&[String]>,
        strip_root: bool,
        cleanup_dir: Option<PathBuf>,
    ) -> Result<ZipTree> {
        let file = File::open(zip_path)
            .map_err(|e| PatchError(format!("cannot open ZIP {}: {e}", zip_path.display())))?;
        let mut zf = ZipArchive::new(file)
            .map_err(|e| PatchError(format!("ZIP archive is damaged: {} ({e})", zip_path.display())))?;
        let label = format!("ZIP {}", zip_path.display());
        let excl: Vec<String> = exclude
            .unwrap_or(&[])
            .iter()
            .map(|e| e.replace('\\', "/").trim_matches('/').to_lowercase())
            .collect();
        let mut raw: Vec<(usize, String, u64, Option<u32>)> = Vec::new();
        for i in 0..zf.len() {
            let f = zf
                .by_index(i)
                .map_err(|e| PatchError(format!("ZIP archive is damaged: {} ({e})", zip_path.display())))?;
            if f.is_dir() {
                continue;
            }
            let name = f.name().replace('\\', "/");
            let mode = f.unix_mode();
            raw.push((i, name, f.size(), mode));
        }
        let tops: HashSet<&str> = raw.iter().map(|(_, n, _, _)| n.split('/').next().unwrap_or("")).collect();
        let strip = strip_root && tops.len() == 1 && raw.iter().all(|(_, n, _, _)| n.contains('/'));
        let mut files: Vec<TreeEntry> = Vec::new();
        for (idx, name, size, mode) in raw {
            let mut parts: Vec<String> = name
                .split('/')
                .filter(|p| !p.is_empty() && *p != ".")
                .map(|p| p.to_string())
                .collect();
            if strip && !parts.is_empty() {
                parts.remove(0);
            }
            if parts.is_empty() || parts.iter().any(|p| p == "..") {
                continue;
            }
            let rel = parts.join("/").to_lowercase();
            if excl.iter().any(|e| rel == *e || rel.starts_with(&format!("{e}/"))) {
                continue;
            }
            if let Some(m) = mode {
                if (m & 0o170000) == 0o120000 {
                    continue; // symlink
                }
            }
            files.push(TreeEntry {
                parts,
                size,
                source: EntrySource::Zip { index: idx },
            });
        }
        if files.is_empty() {
            if let Some(dir) = &cleanup_dir {
                let _ = fs::remove_dir_all(dir);
            }
            bail!("ZIP archive has no files: {}", zip_path.display());
        }
        Ok(ZipTree {
            label,
            zf,
            files,
            cleanup_dir,
        })
    }
}

impl Tree for ZipTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        let index = match &e.source {
            EntrySource::Zip { index, .. } => *index,
            _ => bail!("not a ZIP entry"),
        };
        let f = self
            .zf
            .by_index(index)
            .map_err(|err| PatchError(format!("bad file in ZIP ({err}): {}", e.parts.join("/"))))?;
        sha256_reader(f).map_err(|err| PatchError(format!("bad file in ZIP ({err}): {}", e.parts.join("/"))))
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        let index = match &e.source {
            EntrySource::Zip { index, .. } => *index,
            _ => bail!("not a ZIP entry"),
        };
        let mut f = self
            .zf
            .by_index(index)
            .map_err(|err| PatchError(format!("bad file in ZIP ({err}): {}", e.parts.join("/"))))?;
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|err| PatchError(format!("bad file in ZIP ({err}): {}", e.parts.join("/"))))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        Ok(())
    }

    fn describe(&self) -> String {
        self.label.clone()
    }

    fn close(&mut self) {
        if let Some(dir) = self.cleanup_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

// ------------------------------------------------------------------ download

pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
        if cfg!(windows) {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn temp_dir(prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}{}_{}_{}", std::process::id(), nanos, n));
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Download url to dest_path. Falls back to the system curl if the built-in TLS fails.
pub fn download_file(url: &str, dest_path: &Path, log: &mut dyn FnMut(&str)) -> Result<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(120))
        .build();
    let first_error: String = match agent.get(url).set("User-Agent", "JackPatch").call() {
        Ok(resp) => {
            let copy_res = (|| -> std::io::Result<()> {
                let mut out = File::create(dest_path)?;
                let mut reader = resp.into_reader();
                std::io::copy(&mut reader, &mut out)?;
                out.flush()
            })();
            match copy_res {
                Ok(()) => {
                    if fs::metadata(dest_path).map(|m| m.len()).unwrap_or(0) == 0 {
                        bail!("download is empty: {url}");
                    }
                    return Ok(());
                }
                Err(e) => e.to_string(),
            }
        }
        // An HTTP error answer (for example 404): curl would get the same answer, so do not retry.
        Err(ureq::Error::Status(code, _)) => bail!("download failed: {url} (HTTP {code})"),
        Err(e) => e.to_string(),
    };
    if let Some(curl) = which("curl") {
        log(&format!("Download failed ({first_error}); trying curl..."));
        let _ = fs::remove_file(dest_path);
        let status = Command::new(&curl)
            .args(["-L", "--fail", "--silent", "--show-error", "-o"])
            .arg(dest_path)
            .arg(url)
            .status();
        match status {
            Ok(s) if s.success()
                && dest_path.is_file()
                && fs::metadata(dest_path).map(|m| m.len()).unwrap_or(0) > 0 =>
            {
                return Ok(())
            }
            Ok(s) => bail!("download failed (curl exit code {}): {url}", s.code().unwrap_or(-1)),
            Err(e) => bail!("download failed: {url} (cannot run curl: {e})"),
        }
    }
    bail!("download failed: {url} ({first_error})");
}

// ------------------------------------------------------------------ edited install files

pub fn hex_bytes(text: &str) -> Result<Vec<u8>> {
    let s: String = text
        .chars()
        .filter(|c| !(c.is_whitespace() || *c == ',' || *c == ':' || *c == '-'))
        .collect();
    let ok = !s.is_empty() && s.len() % 2 == 0 && s.chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        bail!("bad hex bytes \"{text}\"");
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let hi = (b[i] as char).to_digit(16).unwrap() as u8;
        let lo = (b[i + 1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Ok(out)
}

pub fn parse_number(v: &serde_json::Value) -> Result<u64> {
    match v {
        serde_json::Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| PatchError(format!("bad number \"{n}\""))),
        serde_json::Value::String(s) => {
            let t = s.trim();
            let parsed = if let Some(rest) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u64::from_str_radix(rest, 16)
            } else {
                t.parse::<u64>()
            };
            parsed.map_err(|_| PatchError(format!("bad number \"{s}\"")))
        }
        _ => bail!("bad number \"{v}\""),
    }
}

pub fn pe_rva_offset(data: &[u8], rva: u64) -> Result<usize> {
    if data.len() < 0x40 || &data[0..2] != b"MZ" {
        bail!("not a PE file");
    }
    let e = u32::from_le_bytes([data[0x3c], data[0x3d], data[0x3e], data[0x3f]]) as usize;
    if e + 24 > data.len() || &data[e..e + 4] != b"PE\0\0" {
        bail!("not a PE file");
    }
    let nsec = u16::from_le_bytes([data[e + 6], data[e + 7]]) as usize;
    let opt = u16::from_le_bytes([data[e + 20], data[e + 21]]) as usize;
    let base = e + 24 + opt;
    for i in 0..nsec {
        let o = base + i * 40;
        if o + 24 > data.len() {
            break;
        }
        let vsz = u32::from_le_bytes([data[o + 8], data[o + 9], data[o + 10], data[o + 11]]) as u64;
        let va = u32::from_le_bytes([data[o + 12], data[o + 13], data[o + 14], data[o + 15]]) as u64;
        let rsz = u32::from_le_bytes([data[o + 16], data[o + 17], data[o + 18], data[o + 19]]) as u64;
        let raw = u32::from_le_bytes([data[o + 20], data[o + 21], data[o + 22], data[o + 23]]) as u64;
        if va <= rva && rva < va + vsz.max(rsz) {
            return Ok((raw + (rva - va)) as usize);
        }
    }
    bail!("RVA {rva:#x} is not inside a section");
}

/// An installed .dat (ZIP) file rewritten with one changed Java string constant.
pub struct ClassConstTree {
    files: Vec<TreeEntry>,
    label: String,
}

impl ClassConstTree {
    pub fn new(install: &Path, patch: &Patch) -> Result<ClassConstTree> {
        let install = abspath(install);
        let dat = patch.dat.as_deref().unwrap_or("");
        let rel = dat.replace('\\', "/");
        let rel = rel.trim_matches('/').to_string();
        let src = rel_join(&install, &rel);
        if !src.is_file() {
            bail!("file not found in the install: {rel}");
        }
        let value = patch
            .replace
            .as_deref()
            .unwrap_or("")
            .replace("{install}", &install.to_string_lossy());
        let find = patch.find.as_deref().unwrap_or("");
        let class = patch.class.as_deref().unwrap_or("");
        let data = classfile::patch_jar_const(&src, class, find.as_bytes(), value.as_bytes())?;
        let label = format!("edit {rel} ({class}: {find:?} -> {value:?})");
        let parts: Vec<String> = rel.split('/').map(|s| s.to_string()).collect();
        let size = data.len() as u64;
        Ok(ClassConstTree {
            files: vec![TreeEntry {
                parts,
                size,
                source: EntrySource::Bytes(Arc::new(data)),
            }],
            label,
        })
    }
}

impl Tree for ClassConstTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        match &e.source {
            EntrySource::Bytes(b) => Ok(hex(&Sha256::digest(b.as_slice()))),
            _ => bail!("not an in-memory entry"),
        }
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        match &e.source {
            EntrySource::Bytes(b) => {
                out.write_all(b)?;
                Ok(())
            }
            _ => bail!("not an in-memory entry"),
        }
    }

    fn describe(&self) -> String {
        self.label.clone()
    }
}

/// An installed file rewritten with a few changed bytes (by PE RVA or file offset).
pub struct FileBytesTree {
    files: Vec<TreeEntry>,
    label: String,
}

impl FileBytesTree {
    pub fn new(install: &Path, patch: &Patch) -> Result<FileBytesTree> {
        let install = abspath(install);
        let file = patch.file.as_deref().unwrap_or("");
        let rel = file.replace('\\', "/");
        let rel = rel.trim_matches('/').to_string();
        let src = rel_join(&install, &rel);
        if !src.is_file() {
            bail!("file not found in the install: {rel}");
        }
        let mut data = fs::read(&src)?;
        let (off, where_): (usize, String) = if let Some(v) = &patch.rva {
            let rva = parse_number(v)?;
            (pe_rva_offset(&data, rva)?, format!("RVA {rva:#x}"))
        } else {
            let v = patch
                .offset
                .as_ref()
                .ok_or_else(|| PatchError("file-bytes needs exactly one of \"rva\" and \"offset\"".into()))?;
            let o = parse_number(v)?;
            (o as usize, format!("offset {o:#x}"))
        };
        let old = hex_bytes(patch.find.as_deref().unwrap_or(""))?;
        let new = hex_bytes(patch.replace.as_deref().unwrap_or(""))?;
        if old.len() != new.len() {
            bail!("file-bytes \"find\" and \"replace\" must have the same length");
        }
        if off > data.len() {
            bail!(
                "{rel} at {where_} is past the end of the file (wrong game version?)"
            );
        }
        let end = (off + old.len()).min(data.len());
        let have = &data[off..end];
        if have == old.as_slice() {
            data.splice(off..off + new.len(), new.iter().cloned());
        } else if have != new.as_slice() {
            bail!(
                "{rel} at {where_} is {}, expected {} (wrong game version?)",
                hex_spaced(have),
                hex_spaced(&old)
            );
        }
        let label = format!(
            "edit {rel} ({where_}: {} -> {})",
            hex_spaced(&old),
            hex_spaced(&new)
        );
        let parts: Vec<String> = rel.split('/').map(|s| s.to_string()).collect();
        let size = data.len() as u64;
        Ok(FileBytesTree {
            files: vec![TreeEntry {
                parts,
                size,
                source: EntrySource::Bytes(Arc::new(data)),
            }],
            label,
        })
    }
}

impl Tree for FileBytesTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        match &e.source {
            EntrySource::Bytes(b) => Ok(hex(&Sha256::digest(b.as_slice()))),
            _ => bail!("not an in-memory entry"),
        }
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        match &e.source {
            EntrySource::Bytes(b) => {
                out.write_all(b)?;
                Ok(())
            }
            _ => bail!("not an in-memory entry"),
        }
    }

    fn describe(&self) -> String {
        self.label.clone()
    }
}

// ------------------------------------------------------------------ opening sources

pub fn open_source(source: &str, cd_dir: &str) -> Result<Box<dyn Tree>> {
    let p = Path::new(source);
    if p.is_file() {
        return Ok(Box::new(IsoTree::open(p, cd_dir)?));
    }
    if p.is_dir() {
        let base = p
            .file_name()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if base == cd_dir.to_lowercase() {
            return Ok(Box::new(FolderTree::new(p)?));
        }
        if let Some(child) = find_child(p, cd_dir) {
            if child.is_dir() {
                return Ok(Box::new(FolderTree::new(&child)?));
            }
        }
        bail!("folder has no \"{cd_dir}\" folder inside: {source}");
    }
    bail!("source not found: {source}");
}

/// Return a tree reader for a patch (or step): ISO/drive folder, downloaded ZIP, local files, or an edited install file.
pub fn open_patch_source(
    patch: &Patch,
    source: Option<&str>,
    log: &mut dyn FnMut(&str),
    install: Option<&Path>,
    home: &Path,
) -> Result<Box<dyn Tree>> {
    match patch.kind.as_str() {
        "copy-tree" => {
            let src = match source {
                Some(s) => s,
                None => bail!("copy-tree needs a source (use --source)"),
            };
            let tree = open_source(src, patch.cd_dir.as_deref().unwrap_or(""))?;
            if patch.include.is_some() || patch.exclude.is_some() {
                Ok(Box::new(FilteredTree::new(
                    tree,
                    patch.include.as_deref(),
                    patch.exclude.as_deref(),
                )?))
            } else {
                Ok(tree)
            }
        }
        "class-const" => {
            let install = match install {
                Some(i) => i,
                None => bail!("class-const needs the install folder"),
            };
            Ok(Box::new(ClassConstTree::new(install, patch)?))
        }
        "file-bytes" => {
            let install = match install {
                Some(i) => i,
                None => bail!("file-bytes needs the install folder"),
            };
            Ok(Box::new(FileBytesTree::new(install, patch)?))
        }
        "zip-overlay" => {
            let url = patch.url.as_deref().unwrap_or("");
            let tmpdir = temp_dir("jackpatch_");
            let zpath = tmpdir.join("patch.zip");
            log(&format!("Downloading {url}"));
            let mut dl_size = 0u64;
            let res: Result<Box<dyn Tree>> = (|| -> Result<Box<dyn Tree>> {
                download_file(url, &zpath, log)?;
                let mut tree = ZipTree::new(&zpath, patch.exclude.as_deref(), true, Some(tmpdir.clone()))?;
                tree.label = format!("download {url}");
                dl_size = fs::metadata(&zpath).map(|m| m.len()).unwrap_or(0);
                Ok(Box::new(tree))
            })();
            match res {
                Ok(t) => {
                    log(&format!("Downloaded {:.1} MB", dl_size as f64 / 1048576.0));
                    Ok(t)
                }
                Err(e) => {
                    let _ = fs::remove_dir_all(&tmpdir);
                    Err(e)
                }
            }
        }
        "files-overlay" => {
            let root_s = patch.from_dir.as_deref().unwrap_or("");
            let root_raw = root_s.replace('\\', "/");
            let root = if is_abs_path(&root_raw) {
                PathBuf::from(&root_raw)
            } else {
                rel_join(home, &root_raw)
            };
            if !root.is_dir() {
                bail!("patch folder not found: {}", root.display());
            }
            log(&format!("Using local files from {}", root.display()));
            Ok(Box::new(LocalTree::new(
                &root,
                patch.exclude.as_deref(),
                patch.include.as_deref(),
            )?))
        }
        other => bail!("unknown patch type: {other}"),
    }
}
