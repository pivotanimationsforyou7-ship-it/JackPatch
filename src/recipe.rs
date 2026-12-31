//! Recipes (`recipes/*.json`): one file per game, with its patches.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::bail;
use crate::err::{PatchError, Result};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Recipe {
    pub id: String,
    pub name: String,
    pub exe: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "string_or_list")]
    pub steam_dir: Option<Vec<String>>,
    // Empty is allowed: such a game is listed so a patch can be built for it in Share.
    #[serde(default)]
    pub patches: Vec<Patch>,
}

fn string_or_list<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Vec<String>>, D::Error> {
    let v: Option<Value> = Option::deserialize(d)?;
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(vec![s])),
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for x in a {
                match x {
                    Value::String(s) => out.push(s),
                    _ => {
                        return Err(serde::de::Error::custom(
                            "\"steam_dir\" must be a folder name or a list of names",
                        ))
                    }
                }
            }
            Ok(Some(out))
        }
        _ => Err(serde::de::Error::custom(
            "\"steam_dir\" must be a folder name or a list of names",
        )),
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Patch {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cd_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rva: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<Patch>>,
    #[serde(rename = "from", default, skip_serializing_if = "Option::is_none")]
    pub from_dir: Option<String>,
    // Local ZIP file to upload when publishing from the window (never saved or sent).
    #[serde(skip)]
    pub local_zip: Option<String>,
    // Set when the patch comes from an installed community entry; not part of recipe files.
    #[serde(skip)]
    pub community: bool,
    #[serde(skip)]
    pub author: String,
    #[serde(skip)]
    pub community_version: String,
}

pub const PATCH_TYPES: [&str; 6] = [
    "copy-tree",
    "zip-overlay",
    "files-overlay",
    "class-const",
    "file-bytes",
    "steps",
];

/// Absolute path with forward slashes (same layout as the Python tool on Windows).
pub fn abspath(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    PathBuf::from(abs.to_string_lossy().replace('\\', "/"))
}

/// True when `s` looks like an absolute path on this platform (both slash kinds count).
pub fn is_abs_path(s: &str) -> bool {
    s.starts_with('/') || s.starts_with('\\') || Path::new(s).is_absolute()
}

pub fn load_recipes(dir: &Path) -> Result<Vec<Recipe>> {
    if !dir.is_dir() {
        bail!("recipe folder not found: {}", dir.display());
    }
    let mut names: Vec<String> = Vec::new();
    for ent in fs::read_dir(dir).map_err(|e| PatchError(format!("cannot read {}: {e}", dir.display())))? {
        let ent = ent?;
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.to_lowercase().ends_with(".json") {
            names.push(name);
        }
    }
    names.sort();
    let mut recipes: Vec<Recipe> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for fn_ in names {
        let path = dir.join(&fn_);
        let text = fs::read_to_string(&path).map_err(|e| PatchError(format!("bad recipe {fn_}: {e}")))?;
        let r: Recipe = serde_json::from_str(&text).map_err(|e| PatchError(format!("bad recipe {fn_}: {e}")))?;
        if r.id.is_empty() || r.name.is_empty() || r.exe.is_empty() {
            for (key, ok) in [("id", !r.id.is_empty()), ("name", !r.name.is_empty()), ("exe", !r.exe.is_empty())] {
                if !ok {
                    bail!("recipe {fn_} is missing \"{key}\"");
                }
            }
        }
        if let Some(list) = &r.steam_dir {
            if list.is_empty() || list.iter().any(|x| x.is_empty()) {
                bail!("recipe {fn_}: \"steam_dir\" must be a folder name or a list of names");
            }
        }
        if seen.contains(&r.id) {
            bail!("duplicate game id \"{}\" in {fn_}", r.id);
        }
        seen.push(r.id.clone());
        for p in &r.patches {
            validate_patch(&format!("game \"{}\"", r.id), p, false)?;
        }
        recipes.push(r);
    }
    if recipes.is_empty() {
        bail!("no recipes found in {}", dir.display());
    }
    Ok(recipes)
}

fn check_names(w: &str, names: &Option<Vec<String>>, key: &str) -> Result<()> {
    if let Some(list) = names {
        if !list.iter().all(|x| !x.is_empty()) {
            bail!("{w}: \"{key}\" must be a list of names");
        }
    }
    Ok(())
}

fn check_dest(w: &str, dest: &str, allow_root: bool) -> Result<()> {
    let d = dest.replace('\\', "/");
    let d = d.trim_matches('/');
    if d.is_empty() || d == "." {
        if allow_root {
            return Ok(());
        }
        bail!("{w}: bad dest \"{dest}\"");
    }
    if is_abs_path(dest) || d.split('/').any(|x| x.is_empty() || x == "." || x == "..") {
        bail!("{w}: bad dest \"{dest}\"");
    }
    Ok(())
}

fn needs(w: &str, kind: &str, key: &str, v: &Option<String>) -> Result<()> {
    match v {
        Some(s) if !s.is_empty() => Ok(()),
        _ => bail!("{w}: {kind} needs \"{key}\""),
    }
}

pub fn validate_patch(where_: &str, p: &Patch, step: bool) -> Result<()> {
    if p.id.is_empty() {
        bail!("{where_}: a patch is missing \"id\"");
    }
    let w = format!("{where_}, patch \"{}\"", p.id);
    if !step && p.name.is_empty() {
        bail!("{where_}: a patch is missing \"name\"");
    }
    if p.kind.is_empty() {
        bail!("{w}: a patch is missing \"type\"");
    }
    if !PATCH_TYPES.contains(&p.kind.as_str()) {
        bail!("{w}: unknown patch type \"{}\"", p.kind);
    }
    match p.kind.as_str() {
        "steps" => {
            if step {
                bail!("{w}: \"steps\" cannot be nested");
            }
            let steps = match &p.steps {
                Some(s) if !s.is_empty() => s,
                _ => bail!("{w}: steps needs a non-empty \"steps\" list"),
            };
            let mut seen: Vec<&str> = Vec::new();
            for st in steps {
                validate_patch(&w, st, true)?;
                if seen.contains(&st.id.as_str()) {
                    bail!("{w}: duplicate step id \"{}\"", st.id);
                }
                seen.push(&st.id);
            }
        }
        "copy-tree" => {
            needs(&w, "copy-tree", "cd_dir", &p.cd_dir)?;
            needs(&w, "copy-tree", "dest", &p.dest)?;
            check_dest(&w, p.dest.as_deref().unwrap_or(""), false)?;
            check_names(&w, &p.include, "include")?;
            check_names(&w, &p.exclude, "exclude")?;
        }
        "zip-overlay" => {
            let url = p.url.as_deref().unwrap_or("");
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                bail!("{w}: zip-overlay needs an http(s) \"url\"");
            }
            check_dest(&w, p.dest.as_deref().unwrap_or("."), true)?;
            check_names(&w, &p.exclude, "exclude")?;
        }
        "files-overlay" => {
            needs(&w, "files-overlay", "from", &p.from_dir)?;
            check_dest(&w, p.dest.as_deref().unwrap_or("."), true)?;
            check_names(&w, &p.exclude, "exclude")?;
            check_names(&w, &p.include, "include")?;
        }
        "class-const" => {
            for (key, v) in [("dat", &p.dat), ("class", &p.class), ("find", &p.find), ("replace", &p.replace)] {
                match v {
                    Some(s) if !s.is_empty() => {}
                    _ => bail!("{w}: class-const needs \"{key}\""),
                }
            }
            let dat = p.dat.as_deref().unwrap();
            let rel = dat.replace('\\', "/");
            let rel = rel.trim_matches('/');
            if rel.is_empty()
                || is_abs_path(dat)
                || rel.split('/').any(|x| x.is_empty() || x == "." || x == "..")
            {
                bail!("{w}: bad \"dat\" path \"{dat}\"");
            }
        }
        _ => {
            // file-bytes
            for (key, v) in [("file", &p.file), ("find", &p.find), ("replace", &p.replace)] {
                match v {
                    Some(s) if !s.is_empty() => {}
                    _ => bail!("{w}: file-bytes needs \"{key}\""),
                }
            }
            let file = p.file.as_deref().unwrap();
            let rel = file.replace('\\', "/");
            let rel = rel.trim_matches('/');
            if rel.is_empty()
                || is_abs_path(file)
                || rel.split('/').any(|x| x.is_empty() || x == "." || x == "..")
            {
                bail!("{w}: bad \"file\" path \"{file}\"");
            }
            if p.rva.is_some() == p.offset.is_some() {
                bail!("{w}: file-bytes needs exactly one of \"rva\" and \"offset\"");
            }
            let old = crate::source::hex_bytes(p.find.as_deref().unwrap())
                .map_err(|e| PatchError(format!("{w}: {e}")))?;
            let new = crate::source::hex_bytes(p.replace.as_deref().unwrap())
                .map_err(|e| PatchError(format!("{w}: {e}")))?;
            if old.len() != new.len() {
                bail!("{w}: file-bytes \"find\" and \"replace\" must have the same length");
            }
        }
    }
    Ok(())
}

/// Destination folder relative to the install; "" means the install folder itself.
pub fn norm_dest(dest: Option<&str>) -> String {
    let raw = dest.unwrap_or(".");
    let raw = if raw.is_empty() { "." } else { raw };
    let d = raw.replace('\\', "/");
    let d = d.trim_matches('/');
    if d == "." {
        String::new()
    } else {
        d.to_string()
    }
}

pub fn dest_path(install: &Path, patch: &Patch) -> PathBuf {
    let rel = norm_dest(patch.dest.as_deref());
    let install = abspath(install);
    if rel.is_empty() {
        install
    } else {
        rel_join(&install, &rel)
    }
}

/// Join a forward-slash relative path onto a base folder.
pub fn rel_join(base: &Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for comp in rel.split('/') {
        if !comp.is_empty() {
            p.push(comp);
        }
    }
    p
}

pub fn find_game<'a>(recipes: &'a [Recipe], game_id: &str) -> Result<&'a Recipe> {
    recipes
        .iter()
        .find(|r| r.id == game_id)
        .ok_or_else(|| PatchError(format!("unknown game \"{game_id}\" (try: list)")))
}

pub fn find_patch<'a>(game: &'a Recipe, patch_id: Option<&str>) -> Result<&'a Patch> {
    match patch_id {
        None => {
            if game.patches.is_empty() {
                bail!("game \"{}\" has no patches", game.id);
            }
            if game.patches.len() == 1 {
                Ok(&game.patches[0])
            } else {
                bail!("game \"{}\" has several patches; choose one with --patch", game.id)
            }
        }
        Some(pid) => game
            .patches
            .iter()
            .find(|p| p.id == pid)
            .ok_or_else(|| PatchError(format!("game \"{}\" has no patch \"{pid}\"", game.id))),
    }
}

/// [(manifest id, patch or step)] - one entry for a plain patch.
pub fn patch_steps(patch: &Patch) -> Vec<(String, &Patch)> {
    if patch.kind == "steps" {
        patch
            .steps
            .iter()
            .flatten()
            .map(|st| (format!("{}/{}", patch.id, st.id), st))
            .collect()
    } else {
        vec![(patch.id.clone(), patch)]
    }
}

pub fn patch_needs_source(patch: &Patch) -> bool {
    if patch.kind == "steps" {
        patch.steps.iter().flatten().any(|st| st.kind == "copy-tree")
    } else {
        patch.kind == "copy-tree"
    }
}

/// The patch (or step) that reads the ISO/folder source.
pub fn source_for_patch(patch: &Patch) -> &Patch {
    if patch.kind == "steps" {
        for st in patch.steps.iter().flatten() {
            if patch_needs_source(st) {
                return st;
            }
        }
    }
    patch
}

pub fn patch_default_source(patch: &Patch) -> Option<String> {
    if let Some(s) = &patch.default_source {
        if !s.is_empty() {
            return Some(s.clone());
        }
    }
    match &source_for_patch(patch).default_source {
        Some(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

pub fn patch_source_label(patch: &Patch) -> &'static str {
    if patch_needs_source(patch) {
        "needs CD/ISO"
    } else if patch.kind == "zip-overlay" {
        "downloads from the web"
    } else if patch.kind == "files-overlay" {
        "uses local files"
    } else {
        "edits game files"
    }
}

pub fn find_child(dir: &Path, name: &str) -> Option<PathBuf> {
    let want = name.to_lowercase();
    let rd = fs::read_dir(dir).ok()?;
    for ent in rd.flatten() {
        let n = ent.file_name();
        let n = n.to_string_lossy();
        if n.to_lowercase() == want {
            return Some(dir.join(ent.file_name()));
        }
    }
    None
}
