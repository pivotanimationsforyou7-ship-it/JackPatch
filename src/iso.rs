//! Read one folder tree inside an ISO 9660 CD image (primary volume descriptor, directory records).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::bail;
use crate::err::{PatchError, Result};
use crate::source::{hex, EntrySource, Tree, TreeEntry};

const SECTOR: u64 = 2048;

#[derive(Clone, Debug)]
struct DirRec {
    name: String,
    lba: u64,
    size: u64,
    flags: u8,
}

pub struct IsoTree {
    pub path: PathBuf,
    file: File,
    pub files: Vec<TreeEntry>,
}

fn read_at(f: &mut File, off: u64, len: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))
        .map_err(|e| PatchError(format!("seek failed in image: {e}")))?;
    let mut buf = vec![0u8; len];
    let mut got = 0usize;
    while got < len {
        match f.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) => return Err(PatchError(format!("read failed in image: {e}"))),
        }
    }
    buf.truncate(got);
    Ok(buf)
}

fn find_root(f: &mut File, path: &Path) -> Result<(u64, u64)> {
    for sec in 16..40u64 {
        let hdr = read_at(f, sec * SECTOR, SECTOR as usize)?;
        if hdr.len() < 190 || &hdr[1..6] != b"CD001" {
            continue;
        }
        if hdr[0] == 1 {
            let rec = &hdr[156..190];
            let lba = u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]) as u64;
            let size = u32::from_le_bytes([rec[10], rec[11], rec[12], rec[13]]) as u64;
            return Ok((lba, size));
        }
    }
    bail!("not an ISO 9660 image: {}", path.display());
}

fn read_dir(f: &mut File, lba: u64, length: u64) -> Result<Vec<DirRec>> {
    let data = read_at(f, lba * SECTOR, length as usize)?;
    let mut out = Vec::new();
    let mut off = 0usize;
    while off < data.len() {
        let rl = data[off] as usize;
        if rl == 0 {
            off = ((off / SECTOR as usize) + 1) * SECTOR as usize;
            continue;
        }
        if rl < 34 || off + rl > data.len() {
            break;
        }
        let r = &data[off..off + rl];
        let flags = r[25];
        let nl = r[32] as usize;
        if 33 + nl <= r.len() {
            let raw_name = &r[33..33 + nl];
            if raw_name != &[0u8][..] && raw_name != &[1u8][..] {
                let name = String::from_utf8_lossy(raw_name).into_owned();
                let name = match name.split_once(';') {
                    Some((n, _)) => n.to_string(),
                    None => name,
                };
                let lba = u32::from_le_bytes([r[2], r[3], r[4], r[5]]) as u64;
                let size = u32::from_le_bytes([r[10], r[11], r[12], r[13]]) as u64;
                out.push(DirRec { name, lba, size, flags });
            }
        }
        off += rl;
    }
    Ok(out)
}

fn find_dir(f: &mut File, root: (u64, u64), parts: &[String]) -> Result<Vec<DirRec>> {
    let (mut lba, mut size) = root;
    let mut entries = read_dir(f, lba, size)?;
    for comp in parts {
        let want = comp.to_uppercase();
        let mut hit = None;
        for e in &entries {
            if (e.flags & 0x02) != 0 && (e.flags & 0x04) == 0 && e.name.to_uppercase() == want {
                hit = Some((e.lba, e.size));
                break;
            }
        }
        let (l, s) = match hit {
            Some(x) => x,
            None => bail!("folder not found in image: {}", parts.join("/")),
        };
        lba = l;
        size = s;
        entries = read_dir(f, lba, size)?;
    }
    Ok(entries)
}

fn walk(
    f: &mut File,
    entries: &[DirRec],
    prefix: &mut Vec<String>,
    files: &mut Vec<TreeEntry>,
) -> Result<()> {
    let mut i = 0usize;
    while i < entries.len() {
        let e = &entries[i];
        let name = e.name.clone();
        if (e.flags & 0x04) != 0 {
            // associated-file record (mastering junk)
            i += 1;
            continue;
        }
        if (e.flags & 0x02) != 0 {
            let sub = read_dir(f, e.lba, e.size)?;
            prefix.push(name);
            walk(f, &sub, prefix, files)?;
            prefix.pop();
            i += 1;
            continue;
        }
        // file; join multi-extent records (flag 0x80) with the same name
        let mut extents: Vec<(u64, u64)> = vec![(e.lba, e.size)];
        let mut flags = e.flags;
        while (flags & 0x80) != 0 && i + 1 < entries.len() && entries[i + 1].name == name {
            i += 1;
            let e2 = &entries[i];
            extents.push((e2.lba, e2.size));
            flags = e2.flags;
        }
        let size = extents.iter().map(|(_, s)| *s).sum();
        let mut parts = prefix.clone();
        parts.push(name);
        files.push(TreeEntry {
            parts,
            size,
            source: EntrySource::Iso { extents },
        });
        i += 1;
    }
    Ok(())
}

impl IsoTree {
    pub fn open(iso_path: &Path, src_dir: &str) -> Result<IsoTree> {
        let mut f = File::open(iso_path)
            .map_err(|e| PatchError(format!("source not found: {} ({e})", iso_path.display())))?;
        let root = find_root(&mut f, iso_path)?;
        let parts: Vec<String> = src_dir
            .replace('\\', "/")
            .split('/')
            .filter(|p| !p.is_empty())
            .map(|s| s.to_string())
            .collect();
        let entries = find_dir(&mut f, root, &parts)?;
        let mut files = Vec::new();
        walk(&mut f, &entries, &mut Vec::new(), &mut files)?;
        if files.is_empty() {
            bail!("folder is empty in image: {src_dir}");
        }
        Ok(IsoTree {
            path: iso_path.to_path_buf(),
            file: f,
            files,
        })
    }

    fn chunks(&mut self, extents: &[(u64, u64)], mut f: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let mut buf = vec![0u8; 1024 * 1024];
        for &(lba, sz) in extents {
            self.file.seek(SeekFrom::Start(lba * SECTOR))?;
            let mut left = sz;
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                let n = self.file.read(&mut buf[..want])?;
                if n == 0 {
                    bail!("short read in image: {}", self.path.display());
                }
                f(&buf[..n])?;
                left -= n as u64;
            }
        }
        Ok(())
    }
}

impl Tree for IsoTree {
    fn files(&self) -> &[TreeEntry] {
        &self.files
    }

    fn sha256(&mut self, e: &TreeEntry) -> Result<String> {
        let extents = match &e.source {
            EntrySource::Iso { extents } => extents.clone(),
            _ => bail!("not an ISO entry"),
        };
        let mut h = Sha256::new();
        self.chunks(&extents, |b| {
            h.update(b);
            Ok(())
        })?;
        Ok(hex(&h.finalize()))
    }

    fn copy_to(&mut self, e: &TreeEntry, out: &mut dyn Write) -> Result<()> {
        let extents = match &e.source {
            EntrySource::Iso { extents } => extents.clone(),
            _ => bail!("not an ISO entry"),
        };
        self.chunks(&extents, |b| {
            out.write_all(b).map_err(PatchError::from)
        })?;
        Ok(())
    }

    fn describe(&self) -> String {
        format!("ISO {}", self.path.display())
    }
}
