//! Steam install detection: registry -> steamapps/libraryfolders.vdf -> steamapps/common/<folder>.

use std::fs;
use std::path::{Path, PathBuf};

use crate::bail;
use crate::err::Result;
use crate::recipe::{abspath, find_child, Recipe};

fn normcase(s: &str) -> String {
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

pub fn path_normcase(p: &Path) -> String {
    normcase(&p.to_string_lossy()).replace('\\', "/")
}

fn steam_root() -> Option<PathBuf> {
    let mut candidates: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        use winreg::RegKey;
        let keys = [
            (HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
        ];
        for (root, sub, name) in keys {
            if let Ok(k) = RegKey::predef(root).open_subkey(sub) {
                if let Ok(v) = k.get_value::<String, _>(name) {
                    if !v.is_empty() {
                        candidates.push(v);
                    }
                }
            }
        }
    }
    let pf86 = std::env::var("ProgramFiles(x86)").ok();
    let pf = std::env::var("ProgramFiles").ok();
    for base in [pf86, pf] {
        if let Some(b) = base {
            let b = b.trim_end_matches(['/', '\\']);
            if !b.is_empty() {
                candidates.push(format!("{b}/Steam"));
            }
        }
    }
    candidates.push("C:/Steam".to_string());
    for c in candidates {
        let p = PathBuf::from(c);
        if p.join("steamapps").is_dir() {
            return Some(p);
        }
    }
    None
}

enum Tok {
    Str(String),
    LBrace,
    RBrace,
}

fn tokenize_vdf(text: &str) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            out.push(Tok::LBrace);
            i += 1;
        } else if c == '}' {
            out.push(Tok::RBrace);
            i += 1;
        } else if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() && (chars[i + 1] == '\\' || chars[i + 1] == '"') {
                    s.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                s.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(s));
        } else {
            i += 1;
        }
    }
    out
}

/// Library root paths listed in a Steam libraryfolders.vdf (old or new format).
pub fn parse_library_folders(text: &str) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    let mut depth = 0i32;
    let mut key: Option<String> = None;
    for tok in tokenize_vdf(text) {
        match tok {
            Tok::LBrace => {
                depth += 1;
                key = None;
            }
            Tok::RBrace => {
                depth = (depth - 1).max(0);
                key = None;
            }
            Tok::Str(value) => {
                let k = match key.take() {
                    None => {
                        key = Some(value);
                        continue;
                    }
                    Some(k) => k,
                };
                let low = k.to_lowercase();
                if depth == 2 && low == "path" {
                    paths.push(value);
                } else if depth == 1 && k.chars().all(|c| c.is_ascii_digit()) && !k.is_empty() {
                    // old format: "1"  "D:\\SteamLibrary"
                    paths.push(value);
                }
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for p in paths {
        if p.trim().is_empty() {
            continue;
        }
        let p = p.replace('\\', "/");
        let p = p.trim_end_matches('/').to_string();
        let k = normcase(&p);
        if !seen.contains(&k) {
            seen.push(k);
            out.push(p);
        }
    }
    out
}

/// The steamapps/common folders of every Steam library, or [].
pub fn steam_common_dirs() -> Vec<PathBuf> {
    let root = match steam_root() {
        Some(r) => r,
        None => return Vec::new(),
    };
    let mut libs: Vec<PathBuf> = vec![root.clone()];
    let vdf = root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(text) = fs::read_to_string(&vdf) {
        for p in parse_library_folders(&text) {
            libs.push(PathBuf::from(p));
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for lib in libs {
        let common = lib.join("steamapps").join("common");
        let k = path_normcase(&common);
        if !seen.contains(&k) && common.is_dir() {
            seen.push(k);
            out.push(common);
        }
    }
    out
}

/// Look for the game in every Steam library's steamapps/common/<steam_dir>.
pub fn steam_find_install(game: &Recipe) -> Option<PathBuf> {
    let names = game.steam_dir.as_ref()?;
    if names.is_empty() {
        return None;
    }
    for common in steam_common_dirs() {
        for name in names {
            if let Some(hit) = find_child(&common, name) {
                if hit.is_dir() && find_child(&hit, &game.exe).is_some() {
                    return Some(abspath(&hit));
                }
            }
        }
    }
    None
}

/// Suggested install folder: auto-detected in a Steam library, else default_dir if it exists.
pub fn default_install(game: &Recipe) -> String {
    if let Some(hit) = steam_find_install(game) {
        return hit.to_string_lossy().into_owned();
    }
    if let Some(d) = &game.default_dir {
        if !d.is_empty() && Path::new(d).is_dir() {
            return d.replace('\\', "/").trim_end_matches('/').to_string();
        }
    }
    String::new()
}

pub fn check_install(game: &Recipe, install: &str) -> Result<()> {
    if !Path::new(install).is_dir() {
        bail!("install folder not found: {install}");
    }
    if find_child(Path::new(install), &game.exe).is_none() {
        bail!(
            "this does not look like the install folder (no \"{}\"): {install}",
            game.exe
        );
    }
    Ok(())
}
