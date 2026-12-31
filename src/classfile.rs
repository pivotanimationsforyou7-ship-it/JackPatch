//! Edit one UTF8 constant in a Java .class file inside a ZIP/DAT, and update its MANIFEST.MF digests.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use base64::Engine as _;
use md5::Md5;
use sha1::Sha1;
use sha2::Digest as _;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::bail;
use crate::err::{PatchError, Result};

/// Replace one UTF8 constant in a Java .class file's constant pool.
///
/// Returns (new bytes, already) where already is true when the constant is
/// already the new value (so applying the patch again is harmless).
pub fn edit_class_constant(data: &[u8], find: &[u8], replace: &[u8]) -> Result<(Vec<u8>, bool)> {
    if replace.len() > 0xFFFF {
        bail!("new string is too long");
    }
    if data.len() < 10 {
        bail!("not a Java class file");
    }
    let magic = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    if magic != 0xCAFEBABE {
        bail!("not a Java class file");
    }
    let cpc = u16::from_be_bytes([data[8], data[9]]) as usize;
    let mut out: Vec<u8> = data[..10].to_vec();
    let mut off = 10usize;
    let mut hits = 0usize;
    let mut already = 0usize;
    let mut i = 1usize;
    while i < cpc {
        if off >= data.len() {
            bail!("truncated Java class file");
        }
        let tag = data[off];
        let (size, extra_slots) = if tag == 1 {
            if off + 3 > data.len() {
                bail!("truncated Java class file");
            }
            let ln = u16::from_be_bytes([data[off + 1], data[off + 2]]) as usize;
            if off + 3 + ln > data.len() {
                bail!("truncated Java class file");
            }
            let s = &data[off + 3..off + 3 + ln];
            if s == find {
                hits += 1;
                out.push(1);
                out.extend_from_slice(&(replace.len() as u16).to_be_bytes());
                out.extend_from_slice(replace);
            } else {
                if s == replace {
                    already += 1;
                }
                out.extend_from_slice(&data[off..off + 3 + ln]);
            }
            (3 + ln, 0usize)
        } else {
            match tag {
                3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => (5usize, 0usize),
                5 | 6 => (9usize, 1usize),
                7 | 8 | 16 => (3usize, 0usize),
                15 => (4usize, 0usize),
                _ => bail!("unsupported constant pool tag {tag}"),
            }
        };
        if off + size > data.len() {
            bail!("truncated Java class file");
        }
        if tag != 1 {
            out.extend_from_slice(&data[off..off + size]);
        }
        off += size;
        i += 1 + extra_slots;
    }
    if hits == 1 {
        out.extend_from_slice(&data[off..]);
        return Ok((out, false));
    }
    if hits == 0 && already == 1 {
        return Ok((data.to_vec(), true));
    }
    bail!(
        "string constant {:?} found {} times in the class (expected 1)",
        String::from_utf8_lossy(find),
        hits
    );
}

/// New text of the manifest after the class's Name block digests are replaced (None if no such block).
fn update_manifest_block(mf: &str, cls: &str, sha1_b64: &str, md5_b64: &str) -> Option<String> {
    let bytes: Vec<char> = mf.chars().collect();
    // lines as (start, content_end, end); content is [start..content_end], ending is [content_end..end]
    let mut lines: Vec<(usize, usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] != '\n' {
            i += 1;
        }
        let mut content_end = i;
        if content_end > start && bytes[content_end - 1] == '\r' {
            content_end -= 1;
        }
        if i < bytes.len() {
            i += 1;
        }
        lines.push((start, content_end, i));
    }
    let header = format!("Name: {cls}");
    let mut k = None;
    for (idx, &(start, content_end, end)) in lines.iter().enumerate() {
        let content: String = bytes[start..content_end].iter().collect();
        if content == header && end > content_end {
            k = Some(idx);
            break;
        }
    }
    let k = k?;
    let mut body: Vec<usize> = Vec::new();
    let mut j = k + 1;
    while j < lines.len() {
        let (start, content_end, end) = lines[j];
        if end == content_end {
            break; // no line ending: body regex needs \r?\n
        }
        if content_end == start {
            break; // blank line
        }
        body.push(j);
        j += 1;
    }
    if body.is_empty() {
        return None;
    }
    let mut out = String::new();
    let first = lines[body[0]].0;
    out.extend(bytes[..first].iter());
    for &bj in &body {
        let (start, content_end, end) = lines[bj];
        let mut content: String = bytes[start..content_end].iter().collect();
        let ending: String = bytes[content_end..end].iter().collect();
        if let Some(pos) = content.find("SHA-1-Digest: ") {
            content.truncate(pos);
            content.push_str("SHA-1-Digest: ");
            content.push_str(sha1_b64);
        }
        if let Some(pos) = content.find("MD5-Digest: ") {
            content.truncate(pos);
            content.push_str("MD5-Digest: ");
            content.push_str(md5_b64);
        }
        out.push_str(&content);
        out.push_str(&ending);
    }
    let last_end = lines[*body.last().unwrap()].2;
    out.extend(bytes[last_end..].iter());
    Some(out)
}

struct ZipItem {
    name: String,
    data: Vec<u8>,
    method: CompressionMethod,
    date: Option<DateTime>,
    unix_mode: Option<u32>,
}

/// New bytes of a ZIP with one class constant changed and its digests updated.
pub fn patch_jar_const(
    zip_path: &Path,
    class_name: &str,
    find: &[u8],
    replace: &[u8],
) -> Result<Vec<u8>> {
    let file = fs::File::open(zip_path).map_err(|e| PatchError(format!("cannot open {}: {e}", zip_path.display())))?;
    let mut zf = ZipArchive::new(file).map_err(|_| PatchError(format!("not a ZIP/DAT file: {}", zip_path.display())))?;
    let cls_name = class_name.replace('\\', "/");
    let cls_name = cls_name.trim_start_matches('/').to_string();
    let mut items: Vec<ZipItem> = Vec::new();
    let mut cls_index: Option<usize> = None;
    for i in 0..zf.len() {
        let mut f = zf
            .by_index(i)
            .map_err(|e| PatchError(format!("bad ZIP file {}: {e}", zip_path.display())))?;
        let name = f.name().to_string();
        let method = f.compression();
        let date = f.last_modified();
        let unix_mode = f.unix_mode();
        let mut data = Vec::new();
        f.read_to_end(&mut data)
            .map_err(|e| PatchError(format!("cannot read {name} from {}: {e}", zip_path.display())))?;
        if name == cls_name {
            cls_index = Some(items.len());
        }
        items.push(ZipItem {
            name,
            data,
            method,
            date,
            unix_mode,
        });
    }
    let idx = match cls_index {
        Some(i) => i,
        None => {
            let base = zip_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            bail!("class \"{cls_name}\" not found in {base}");
        }
    };
    let (new_cls, already) = edit_class_constant(&items[idx].data, find, replace)?;
    if already {
        return Ok(fs::read(zip_path)?);
    }
    items[idx].data = new_cls.clone();
    if let Some(mf_idx) = items.iter().position(|it| it.name == "META-INF/MANIFEST.MF") {
        // Python reads/writes the manifest as latin-1; do the same (1 byte = 1 char).
        let mf: String = items[mf_idx].data.iter().map(|&b| b as char).collect();
        let sha1_b64 = base64::engine::general_purpose::STANDARD.encode(Sha1::digest(&new_cls));
        let md5_b64 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&new_cls));
        if let Some(new_mf) = update_manifest_block(&mf, &cls_name, &sha1_b64, &md5_b64) {
            items[mf_idx].data = new_mf.chars().map(|c| c as u8).collect();
        }
    }
    let mut cursor = Cursor::new(Vec::<u8>::new());
    {
        let mut zw = ZipWriter::new(&mut cursor);
        for it in &items {
            let method = match it.method {
                CompressionMethod::Stored => CompressionMethod::Stored,
                _ => CompressionMethod::Deflated,
            };
            let mut opts = SimpleFileOptions::default()
                .compression_method(method)
                .large_file(false);
            if let Some(d) = it.date {
                opts = opts.last_modified_time(d);
            }
            if let Some(m) = it.unix_mode {
                opts = opts.unix_permissions(m & 0o7777);
            }
            zw.start_file(it.name.as_str(), opts)
                .map_err(|e| PatchError(format!("cannot write ZIP: {e}")))?;
            zw.write_all(&it.data)
                .map_err(|e| PatchError(format!("cannot write ZIP: {e}")))?;
        }
        zw.finish().map_err(|e| PatchError(format!("cannot write ZIP: {e}")))?;
    }
    Ok(cursor.into_inner())
}
