//! Community patches: a shared upload store (Supabase; see `server/setup.sql`).
//!
//! The store is a `patches` table listed over its REST API and a `publish_patch`
//! function that checks the upload. There is no index file: the list comes from
//! the table. Entries are saved as `<key>.json` in `<home>/community/` and loaded
//! like local recipes: a new game id adds a game, an existing game id gets the
//! new patches added.
//!
//! Installed entries are updated automatically when a listed entry has a
//! different `version` than the installed one.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::bail;
use crate::err::{PatchError, Result};
use crate::recipe::{is_abs_path, load_recipes, rel_join, validate_patch, Patch, Recipe};
use crate::source::{self, LocalTree, Tree};

/// Public Storage bucket that holds uploaded patch files (see `server/storage_setup.sql`).
pub const PACK_BUCKET: &str = "community";
/// Largest ZIP JackPatch uploads (the bucket limit is 50 MB).
pub const MAX_PACK_BYTES: u64 = 50 * 1024 * 1024;

/// https URL, or a loopback http URL (used only with a local test store).
fn allowed_zip_url(u: &str) -> bool {
    u.starts_with("https://") || u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:")
}

/// Shared store in a Supabase project (see `server/README.md`).
pub const DEFAULT_STORE_URL: &str = "https://nfjqtnzznhiuqslwlfng.supabase.co";
pub const DEFAULT_STORE_KEY: &str = "sb_publishable_6a6dwLocRWUno04oXt91JA_YEA3OaeC";

/// Store base URL and publishable key: the environment variables
/// `JACKPATCH_COMMUNITY_URL` / `JACKPATCH_COMMUNITY_API_KEY` win when they are set.
pub fn store_config() -> (String, String) {
    let url = match std::env::var("JACKPATCH_COMMUNITY_URL") {
        Ok(v) if v.starts_with("https://") || v.starts_with("http://") => {
            v.trim().trim_end_matches('/').to_string()
        }
        _ => DEFAULT_STORE_URL.trim_end_matches('/').to_string(),
    };
    let key = match std::env::var("JACKPATCH_COMMUNITY_API_KEY") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => DEFAULT_STORE_KEY.to_string(),
    };
    (url, key)
}

fn check_store(url: &str, api_key: &str) -> Result<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!("the community store URL must start with https:// or http://");
    }
    if url.contains("YOUR-PROJECT") || api_key == "sb_publishable_REPLACE_ME" || api_key.is_empty() {
        bail!("the community store is not set up yet (see server/README.md)");
    }
    Ok(())
}

/// One community patch: shown in the list and saved to `<home>/community/<key>.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    pub recipe: Recipe,
    /// Random token that proves the uploader owns the key. Kept on this PC only
    /// (inside `community/<key>.json`) and never sent anywhere except as the
    /// `p_edit_token` argument of `publish_patch`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub edit_token: String,
}

fn one_line(t: &str) -> bool {
    !t.chars().any(|c| c.is_control())
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn valid_id(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 64
        && t.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn check_community_patch(w: &str, p: &Patch, step: bool) -> Result<()> {
    if p.kind == "files-overlay" {
        bail!(
            "{w}: patch \"{}\" uses type \"files-overlay\" (files from the uploader's PC); not allowed in community patches",
            p.id
        );
    }
    if p.default_source.is_some() {
        bail!(
            "{w}: patch \"{}\": \"default_source\" is not allowed in community patches",
            p.id
        );
    }
    if p.id.len() > 64
        || !p
            .id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' || c == '.')
        || p.id.contains("..")
    {
        bail!("{w}: bad patch id \"{}\"", p.id);
    }
    if !step
        && (p.name.is_empty() || p.name.chars().count() > 100 || !one_line(&p.name))
    {
        bail!(
            "{w}: patch \"{}\": bad name (1 to 100 characters, one line)",
            p.id
        );
    }
    if let Some(n) = &p.note {
        if n.chars().count() > 1000 || !one_line(n) {
            bail!(
                "{w}: patch \"{}\": note must be one line (max 1000 characters)",
                p.id
            );
        }
    }
    if p.kind == "zip-overlay" {
        let u = p.url.as_deref().unwrap_or("");
        if !allowed_zip_url(u)
            || u.len() > 400
            || u.chars().any(|c| c.is_whitespace())
            || u.contains("..")
        {
            bail!(
                "{w}: patch \"{}\": a community zip-overlay needs an https:// \"url\"",
                p.id
            );
        }
    }
    if p.kind == "file-bytes" {
        for (k, v) in [("find", &p.find), ("replace", &p.replace)] {
            let len = v
                .as_deref()
                .and_then(|s| source::hex_bytes(s).ok())
                .map(|b| b.len())
                .unwrap_or(0);
            if len == 0 || len > 256 {
                bail!(
                    "{w}: patch \"{}\": \"{k}\" must be 1 to 256 bytes of hex",
                    p.id
                );
            }
        }
    }
    if let Some(steps) = &p.steps {
        if p.kind == "steps" && (steps.is_empty() || steps.len() > 32) {
            bail!("{w}: patch \"{}\": steps needs 1 to 32 steps", p.id);
        }
        for st in steps {
            check_community_patch(w, st, true)?;
        }
    }
    Ok(())
}

/// Check a community entry against the community rules. Used for the list from
/// the store, the upload form and the installed files in `community/`.
pub fn validate_entry(e: &Entry, where_: &str) -> Result<()> {
    if !valid_key(&e.key) {
        bail!(
            "{where_}: bad key \"{}\" (use lowercase letters, digits, - and _)",
            e.key
        );
    }
    if e.name.trim().is_empty() || e.name.chars().count() > 100 || !one_line(&e.name) {
        bail!("{where_}: a \"name\" is needed (1 to 100 characters, one line)");
    }
    if e.author.chars().count() > 60 || !one_line(&e.author) {
        bail!("{where_}: \"author\": max 60 characters, one line");
    }
    if e.description.chars().count() > 500 || !one_line(&e.description) {
        bail!("{where_}: \"description\": max 500 characters, one line");
    }
    if e.version.chars().count() > 40 || !one_line(&e.version) {
        bail!("{where_}: \"version\": max 40 characters, one line");
    }
    let r = &e.recipe;
    if r.id.is_empty() || r.name.is_empty() || r.exe.is_empty() {
        bail!("{where_}: recipe needs \"id\", \"name\" and \"exe\"");
    }
    if r.default_dir.is_some() || r.steam_dir.is_some() {
        bail!("{where_}: \"default_dir\" and \"steam_dir\" are not allowed in a community recipe");
    }
    if !valid_id(&r.id) {
        bail!(
            "{where_}: bad game id \"{}\" (lowercase letters, digits, - and _)",
            r.id
        );
    }
    if r.name.chars().count() > 100 || !one_line(&r.name) {
        bail!("{where_}: bad game name (1 to 100 characters, one line)");
    }
    let low = r.exe.to_lowercase();
    let exe_ok = low.ends_with(".exe")
        && r.exe.len() > 4
        && r.exe.len() <= 124
        && !r.exe.starts_with('.')
        && one_line(&r.exe)
        && r.exe
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _.-()[]{}!+,&$@#~+=;'".contains(c));
    if !exe_ok {
        bail!(
            "{where_}: bad \"exe\" \"{}\" (use a plain .exe file name that is in the game folder)",
            r.exe
        );
    }
    if r.patches.is_empty() || r.patches.len() > 16 {
        bail!("{where_}: a community recipe needs 1 to 16 patches");
    }
    let w = format!("{where_}, game \"{}\"", r.id);
    for p in &r.patches {
        validate_patch(&w, p, false)?;
    }
    for p in &r.patches {
        check_community_patch(&w, p, false)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ store REST calls

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build()
}

fn store_request(agent: &ureq::Agent, method: &str, url: &str, api_key: &str) -> ureq::Request {
    let mut r = match method {
        "POST" => agent.post(url),
        _ => agent.get(url),
    };
    r = r
        .set("apikey", api_key)
        .set("User-Agent", "JackPatch")
        .set("Accept", "application/json");
    // Legacy anon keys are JWTs and also need the Authorization header; new
    // publishable keys (sb_publishable_...) go on the apikey header only.
    if api_key.starts_with("eyJ") {
        r = r.set("Authorization", &format!("Bearer {api_key}"));
    }
    r
}

fn error_message(code: u16, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(m) = v.get("message").and_then(|m| m.as_str()) {
            if !m.is_empty() {
                return format!("{m} (HTTP {code})");
            }
        }
    }
    format!("the community store answered with HTTP {code}")
}

fn read_answer(res: std::result::Result<ureq::Response, ureq::Error>) -> Result<String> {
    match res {
        Ok(resp) => resp
            .into_string()
            .map_err(|e| PatchError(format!("cannot read the community store answer: {e}"))),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(PatchError(error_message(code, &body)))
        }
        Err(e) => Err(PatchError(format!(
            "cannot reach the community store: {e}"
        ))),
    }
}

#[derive(Deserialize)]
struct StoreRow {
    key: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    version: String,
    recipe: Recipe,
}

/// Download the listed community patches from the store at `base`.
pub fn fetch_list_from(
    base: &str,
    api_key: &str,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<Entry>> {
    check_store(base, api_key)?;
    let url = format!(
        "{}/rest/v1/patches?select=key,name,author,description,version,recipe,updated_at&order=key.asc&limit=500",
        base.trim_end_matches('/')
    );
    let a = agent();
    let text = read_answer(store_request(&a, "GET", &url, api_key).call())?;
    let rows: Vec<Value> = serde_json::from_str(&text)
        .map_err(|_| PatchError("bad answer from the community store (expected a list)".into()))?;
    let mut out: Vec<Entry> = Vec::new();
    for row in rows {
        let key = row
            .get("key")
            .and_then(|k| k.as_str())
            .unwrap_or("")
            .to_string();
        let row: StoreRow = match serde_json::from_value(row) {
            Ok(r) => r,
            Err(e) => {
                log(&format!("Skipping a community patch (bad data): {e}"));
                continue;
            }
        };
        let e = Entry {
            key: row.key,
            name: row.name,
            author: row.author,
            description: row.description,
            version: row.version,
            recipe: row.recipe,
            edit_token: String::new(),
        };
        match validate_entry(&e, &format!("community patch \"{key}\"")) {
            Ok(()) => out.push(e),
            Err(err) => log(&format!("Skipping a community patch that failed the checks: {err}")),
        }
    }
    Ok(out)
}

/// Upload one entry to the store at `base`. Returns "added" or "updated".
pub fn publish_entry_to(
    base: &str,
    api_key: &str,
    e: &Entry,
    edit_token: &str,
) -> Result<String> {
    check_store(base, api_key)?;
    validate_entry(e, &format!("community patch \"{}\"", e.key))?;
    if edit_token.len() != 32
        || !edit_token
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        bail!("bad edit token");
    }
    let url = format!("{}/rest/v1/rpc/publish_patch", base.trim_end_matches('/'));
    let body = json!({
        "p_key": e.key,
        "p_name": e.name,
        "p_author": e.author,
        "p_description": e.description,
        "p_version": e.version,
        "p_recipe": e.recipe,
        "p_edit_token": edit_token,
    })
    .to_string();
    let a = agent();
    let req = store_request(&a, "POST", &url, api_key).set("Content-Type", "application/json");
    let text = read_answer(req.send_string(&body))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| {
        PatchError(format!(
            "unexpected answer from the community store: {text}"
        ))
    })?;
    Ok(v.get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("published")
        .to_string())
}

/// Random edit token (32 lowercase hex characters).
pub fn new_edit_token() -> String {
    let mut b = [0u8; 16];
    if getrandom::getrandom(&mut b).is_err() {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        h.update(t.to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        b.copy_from_slice(&h.finalize()[..16]);
    }
    source::hex(&b)
}

// ------------------------------------------------------------------ installed entries

pub fn community_dir(home: &Path) -> PathBuf {
    home.join("community")
}

fn entry_path(home: &Path, key: &str) -> PathBuf {
    community_dir(home).join(format!("{key}.json"))
}

/// Save an entry to `<home>/community/<key>.json`.
pub fn install_entry(home: &Path, e: &Entry) -> Result<PathBuf> {
    validate_entry(e, &format!("community patch \"{}\"", e.key))?;
    let dir = community_dir(home);
    fs::create_dir_all(&dir)
        .map_err(|err| PatchError(format!("cannot create {}: {err}", dir.display())))?;
    let path = entry_path(home, &e.key);
    let tmp = path.with_extension("json.tmp");
    let mut text = serde_json::to_string_pretty(e)
        .map_err(|err| PatchError(format!("cannot write {}: {err}", path.display())))?;
    text.push('\n');
    fs::write(&tmp, text)
        .map_err(|err| PatchError(format!("cannot write {}: {err}", path.display())))?;
    fs::rename(&tmp, &path)
        .map_err(|err| PatchError(format!("cannot write {}: {err}", path.display())))?;
    Ok(path)
}

/// Delete `<home>/community/<key>.json`. Returns false when it was not there.
pub fn remove_entry(home: &Path, key: &str) -> Result<bool> {
    if !valid_key(key) {
        bail!("bad community patch key \"{key}\"");
    }
    let path = entry_path(home, key);
    if !path.is_file() {
        return Ok(false);
    }
    fs::remove_file(&path)
        .map_err(|e| PatchError(format!("cannot remove {}: {e}", path.display())))?;
    Ok(true)
}

/// Installed entries from `<home>/community`, sorted by key.
/// Damaged or rejected files are skipped and their file names returned in the second list.
pub fn installed(home: &Path) -> (Vec<Entry>, Vec<String>) {
    let dir = community_dir(home);
    let mut names: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let n = ent.file_name().to_string_lossy().into_owned();
            if n.to_lowercase().ends_with(".json") {
                names.push(n);
            }
        }
    }
    names.sort();
    let mut out: Vec<Entry> = Vec::new();
    let mut bad: Vec<String> = Vec::new();
    for n in names {
        let parsed = fs::read_to_string(dir.join(&n))
            .ok()
            .and_then(|t| serde_json::from_str::<Entry>(&t).ok())
            .filter(|e| n == format!("{}.json", e.key) && validate_entry(e, &n).is_ok());
        match parsed {
            Some(e) => out.push(e),
            None => bad.push(n),
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    (out, bad)
}

/// Built-in recipes from `<home>/recipes` plus installed community entries merged in.
/// A community entry for an existing game id adds its patches to that game; a patch id
/// that the game already has is skipped (the built-in or earlier patch is kept).
pub fn load_all(home: &Path) -> Result<Vec<Recipe>> {
    let mut recipes = load_recipes(&home.join("recipes"))?;
    let (entries, bad) = installed(home);
    for n in &bad {
        eprintln!("Skipping damaged community patch file: community/{n}");
    }
    for e in entries {
        let mut r = e.recipe.clone();
        for p in &mut r.patches {
            p.community = true;
            p.author = e.author.clone();
            p.community_version = e.version.clone();
        }
        if let Some(existing) = recipes.iter_mut().find(|g| g.id == r.id) {
            for p in r.patches {
                if !existing.patches.iter().any(|q| q.id == p.id) {
                    existing.patches.push(p);
                }
            }
        } else {
            recipes.push(r);
        }
    }
    Ok(recipes)
}

// ------------------------------------------------------------------ sync and publish

/// Result of a list + auto-update pass.
pub struct Sync {
    pub entries: Vec<Entry>,
    /// (key, old version, new version) of installed entries that were updated.
    pub updated: Vec<(String, String, String)>,
}

/// List the store, and update every installed entry whose listed `version` differs.
pub fn fetch_and_sync_from(
    home: &Path,
    base: &str,
    api_key: &str,
    log: &mut dyn FnMut(&str),
) -> Result<Sync> {
    let entries = fetch_list_from(base, api_key, log)?;
    let (installed_list, _) = installed(home);
    let mut updated: Vec<(String, String, String)> = Vec::new();
    for inst in &installed_list {
        let remote = match entries.iter().find(|e| e.key == inst.key) {
            Some(r) => r,
            None => continue,
        };
        if remote.version == inst.version {
            continue;
        }
        let mut e = remote.clone();
        e.edit_token = inst.edit_token.clone();
        match install_entry(home, &e) {
            Ok(_) => {
                log(&format!(
                    "Community patch updated: {} (v{} -> v{})",
                    e.name,
                    if inst.version.is_empty() { "-" } else { &inst.version },
                    if e.version.is_empty() { "-" } else { &e.version }
                ));
                updated.push((e.key.clone(), inst.version.clone(), e.version.clone()));
            }
            Err(err) => log(&format!(
                "Could not update community patch \"{}\": {err}",
                inst.key
            )),
        }
    }
    Ok(Sync { entries, updated })
}

/// Default entry name when the upload form leaves it empty.
pub fn default_name(recipe: &Recipe) -> String {
    if recipe.patches.len() == 1 && !recipe.patches[0].name.is_empty() {
        recipe.patches[0].name.clone()
    } else {
        recipe.name.clone()
    }
}

/// Zip the files a `files-overlay` patch would copy (with its `include` / `exclude`).
fn zip_overlay_files(patch: &Patch, home: &Path) -> Result<Vec<u8>> {
    let root_s = patch.from_dir.as_deref().unwrap_or("");
    let root_raw = root_s.replace('\\', "/");
    let root = if is_abs_path(&root_raw) {
        PathBuf::from(&root_raw)
    } else {
        rel_join(home, &root_raw)
    };
    if !root.is_dir() {
        bail!("patch \"{}\": folder not found: {}", patch.id, root.display());
    }
    let mut tree = LocalTree::new(&root, patch.exclude.as_deref(), patch.include.as_deref())?;
    let entries: Vec<_> = tree.files().to_vec();
    let mut total: u64 = 0;
    for e in &entries {
        total += e.size;
    }
    if total > MAX_PACK_BYTES {
        bail!(
            "patch \"{}\": the files in {} are {:.1} MB; the upload limit is {} MB",
            patch.id,
            root.display(),
            total as f64 / 1048576.0,
            MAX_PACK_BYTES / 1048576
        );
    }
    let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for e in &entries {
        let name = e.parts.join("/");
        zw.start_file(name.clone(), opts)
            .map_err(|err| PatchError(format!("cannot zip {name}: {err}")))?;
        tree.copy_to(e, &mut zw)?;
    }
    let cur = zw
        .finish()
        .map_err(|_| PatchError(format!("cannot zip {}", root.display())))?;
    Ok(cur.into_inner())
}

/// Upload one ZIP to the public `community` bucket. Returns its public URL.
pub fn upload_pack(base: &str, api_key: &str, key: &str, data: &[u8]) -> Result<String> {
    check_store(base, api_key)?;
    if !valid_key(key) {
        bail!("bad community patch key \"{key}\" (use lowercase letters, digits, - and _)");
    }
    let base = base.trim_end_matches('/');
    let path = format!("packs/{key}/{}.zip", new_edit_token());
    let url = format!("{base}/storage/v1/object/{PACK_BUCKET}/{path}");
    let a = agent();
    // Supabase Storage always reads the key from the Authorization header.
    let req = a
        .post(&url)
        .set("apikey", api_key)
        .set("Authorization", &format!("Bearer {api_key}"))
        .set("User-Agent", "JackPatch")
        .set("Accept", "application/json")
        .set("Content-Type", "application/zip")
        .set("x-upsert", "false");
    read_answer(req.send_bytes(data))?;
    Ok(format!("{base}/storage/v1/object/public/{PACK_BUCKET}/{path}"))
}

fn convert_patch(
    p: &mut Patch,
    home: &Path,
    upload: &mut dyn FnMut(&[u8]) -> Result<String>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    p.default_source = None;
    if let Some(zpath) = p.local_zip.take() {
        let path = PathBuf::from(&zpath);
        let meta = fs::metadata(&path)
            .map_err(|e| PatchError(format!("cannot read ZIP file {zpath}: {e}")))?;
        if meta.len() > MAX_PACK_BYTES {
            bail!(
                "patch \"{}\": the ZIP file is {:.1} MB; the upload limit is {} MB",
                p.id,
                meta.len() as f64 / 1048576.0,
                MAX_PACK_BYTES / 1048576
            );
        }
        let bytes = fs::read(&path)
            .map_err(|e| PatchError(format!("cannot read ZIP file {zpath}: {e}")))?;
        log(&format!(
            "Uploading ZIP file for patch \"{}\" ({:.1} KB)...",
            p.id,
            bytes.len() as f64 / 1024.0
        ));
        let url = upload(&bytes)?;
        log(&format!("Uploaded to {url}"));
        p.kind = "zip-overlay".to_string();
        p.url = Some(url);
        p.from_dir = None;
        p.include = None;
    } else if p.kind == "files-overlay" {
        let bytes = zip_overlay_files(p, home)?;
        log(&format!(
            "Uploading files for patch \"{}\" ({:.1} KB)...",
            p.id,
            bytes.len() as f64 / 1024.0
        ));
        let url = upload(&bytes)?;
        log(&format!("Uploaded to {url}"));
        p.kind = "zip-overlay".to_string();
        p.url = Some(url);
        p.from_dir = None;
        // The files inside the ZIP are already filtered; nothing left to include.
        p.include = None;
    } else if p.kind == "zip-overlay" {
        let u = p.url.as_deref().unwrap_or("");
        if !allowed_zip_url(u) {
            bail!(
                "the patch \"{}\" downloads from a non-HTTPS URL ({}); use an https:// link before sharing.",
                p.id,
                u
            );
        }
    }
    if let Some(steps) = p.steps.as_mut() {
        for st in steps.iter_mut() {
            convert_patch(st, home, upload, log)?;
        }
    }
    Ok(())
}

/// Build an entry from a local recipe and upload its files. Drops local-only
/// fields (`default_dir`, `steam_dir`, `default_source`); every `files-overlay`
/// patch has its folder zipped, uploaded to the store and becomes a
/// `zip-overlay` patch that downloads from the store.
pub fn upload_entry_from_recipe(
    home: &Path,
    base: &str,
    api_key: &str,
    key: &str,
    name: &str,
    author: &str,
    version: &str,
    description: &str,
    recipe: &Recipe,
    log: &mut dyn FnMut(&str),
) -> Result<Entry> {
    let key_t = key.trim();
    if !valid_key(key_t) {
        bail!("bad community patch key \"{key_t}\" (use lowercase letters, digits, - and _)");
    }
    check_store(base, api_key)?;
    let mut r = recipe.clone();
    r.default_dir = None;
    r.steam_dir = None;
    for p in &mut r.patches {
        let mut upload = |bytes: &[u8]| upload_pack(base, api_key, key_t, bytes);
        convert_patch(p, home, &mut upload, log)?;
    }
    let name = if name.trim().is_empty() {
        default_name(&r)
    } else {
        name.trim().to_string()
    };
    let e = Entry {
        key: key_t.to_string(),
        name,
        author: author.trim().to_string(),
        description: description.trim().to_string(),
        version: version.trim().to_string(),
        recipe: r,
        edit_token: String::new(),
    };
    validate_entry(&e, &format!("community patch \"{}\"", e.key))?;
    Ok(e)
}

/// Read and check one recipe file (`<home>/recipes/<file>.json` or any path).
pub fn recipe_from_file(path: &Path) -> Result<Recipe> {
    let text = fs::read_to_string(path)
        .map_err(|e| PatchError(format!("cannot read {}: {e}", path.display())))?;
    let r: Recipe = serde_json::from_str(&text)
        .map_err(|e| PatchError(format!("bad recipe {}: {e}", path.display())))?;
    if r.id.is_empty() || r.name.is_empty() || r.exe.is_empty() {
        bail!("recipe {} needs \"id\", \"name\" and \"exe\"", path.display());
    }
    if r.patches.is_empty() {
        bail!("recipe {} needs \"patches\"", path.display());
    }
    for p in &r.patches {
        validate_patch(&format!("game \"{}\"", r.id), p, false)?;
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_zip_is_uploaded_and_becomes_download() {
        let zip = std::env::temp_dir().join("jackpatch-community-test.zip");
        std::fs::write(&zip, b"PKok").unwrap();
        let mut p = Patch {
            id: "p".into(),
            name: "P".into(),
            kind: "zip-overlay".into(),
            local_zip: Some(zip.to_string_lossy().into_owned()),
            dest: Some(".".into()),
            ..Default::default()
        };
        let mut uploaded: Vec<u8> = Vec::new();
        let mut upload = |b: &[u8]| -> Result<String> {
            uploaded.extend_from_slice(b);
            Ok("https://example.test/packs/k/a.zip".to_string())
        };
        let mut log = |_: &str| {};
        convert_patch(&mut p, Path::new("."), &mut upload, &mut log).unwrap();
        assert_eq!(p.kind, "zip-overlay");
        assert_eq!(p.url.as_deref(), Some("https://example.test/packs/k/a.zip"));
        assert!(p.local_zip.is_none());
        assert_eq!(uploaded, b"PKok");
        validate_patch("game \"g\"", &p, false).unwrap();
        let _ = std::fs::remove_file(&zip);
    }
}
