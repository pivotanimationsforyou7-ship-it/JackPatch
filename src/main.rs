//! JackPatch - data-only no-CD / hard-drive patches for disc-era games (Rust port).
//!
//! Run without arguments for the window; other commands:
//!
//!     jackpatch list
//!     jackpatch apply <game> [--dir DIR] [--source PATH] [--patch ID] [--yes]
//!     jackpatch undo  <game> [--dir DIR] [--patch ID] [--yes]
//!     jackpatch community list|add|remove|publish ...
//!     jackpatch menu
//!
//! A recipe in recipes/<game>.json describes one game and its patches. Patch types:
//! copy-tree, zip-overlay, files-overlay, class-const, file-bytes and steps.
//! Every change is recorded in <install>/.jackpatch/manifest.json; files a patch
//! overwrites are copied to <install>/.jackpatch/backup/ first, so "undo" can
//! restore them.

mod classfile;
mod community;
mod err;
mod gui;
mod iso;
mod ops;
mod recipe;
mod source;
mod state;
mod steam;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use err::{PatchError, Result};
use recipe::{
    find_game, find_patch, norm_dest, patch_default_source, patch_needs_source, patch_source_label,
    patch_steps, source_for_patch, Patch, Recipe,
};
use state::State;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Folder that holds recipes/ and local patch files: next to the exe, else the current folder.
fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let exe = exe_dir();
        if exe.join("recipes").is_dir() {
            return exe;
        }
        if let Ok(cwd) = std::env::current_dir() {
            if cwd.join("recipes").is_dir() {
                return cwd;
            }
        }
        exe
    })
}

// ------------------------------------------------------------------ helpers

fn clean_path(text: &str) -> String {
    let s = text.trim();
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 && chars[0] == chars[chars.len() - 1] && (chars[0] == '"' || chars[0] == '\'') {
        return chars[1..chars.len() - 1].iter().collect::<String>().trim().to_string();
    }
    s.to_string()
}

fn ask(prompt: &str) -> String {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => {
            println!("\nStopped.");
            std::process::exit(1);
        }
        Ok(_) => line.trim().to_string(),
    }
}

fn confirm(prompt: &str, default: bool) -> bool {
    loop {
        let s = ask(prompt).to_lowercase();
        if s.is_empty() {
            return default;
        }
        if s == "y" || s == "yes" {
            return true;
        }
        if s == "n" || s == "no" {
            return false;
        }
        println!("Please answer y or n.");
    }
}

fn val_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn patch_step_lines(p: &Patch, indent: &str) -> Vec<String> {
    let d = norm_dest(p.dest.as_deref());
    let dest = if d.is_empty() { "(install folder)".to_string() } else { d };
    match p.kind.as_str() {
        "copy-tree" => vec![format!(
            "{indent}folder \"{}\" -> \"{dest}\"",
            p.cd_dir.as_deref().unwrap_or("-")
        )],
        "zip-overlay" => vec![format!("{indent}ZIP {} -> \"{dest}\"", p.url.as_deref().unwrap_or(""))],
        "files-overlay" => vec![format!(
            "{indent}local folder \"{}\" -> \"{dest}\"",
            p.from_dir.as_deref().unwrap_or("")
        )],
        "class-const" => vec![format!(
            "{indent}string {:?} -> {:?} in {} ({})",
            p.find.as_deref().unwrap_or(""),
            p.replace.as_deref().unwrap_or(""),
            p.class.as_deref().unwrap_or(""),
            p.dat.as_deref().unwrap_or("")
        )],
        "file-bytes" => {
            let loc = if let Some(r) = &p.rva {
                format!("RVA {}", val_text(r))
            } else {
                format!("offset {}", p.offset.as_ref().map(val_text).unwrap_or_default())
            };
            vec![format!(
                "{indent}bytes {} -> {} in {} ({loc})",
                p.find.as_deref().unwrap_or(""),
                p.replace.as_deref().unwrap_or(""),
                p.file.as_deref().unwrap_or("")
            )]
        }
        _ => {
            let mut lines = Vec::new();
            for st in p.steps.iter().flatten() {
                lines.push(format!("{indent}{}:", st.id));
                lines.extend(patch_step_lines(st, &format!("{indent}  ")));
            }
            lines
        }
    }
}

fn print_recipe_list(recipes: &[Recipe]) {
    for g in recipes {
        println!("\n{}  [{}]", g.name, g.id);
        println!("  exe:     {}", g.exe);
        if let Some(names) = &g.steam_dir {
            println!("  steam:   {} (searched in all Steam libraries)", names.join(", "));
        }
        if let Some(d) = &g.default_dir {
            println!("  default: {d}");
        }
        println!("  patches:");
        for p in &g.patches {
            let tag = if p.community { "community, " } else { "" };
            println!("    {} - {} ({}{})", p.id, p.name, tag, patch_source_label(p));
            for line in patch_step_lines(p, "      ") {
                println!("{line}");
            }
            if let Some(s) = patch_default_source(p) {
                println!("      default source: {s}");
            }
            if let Some(n) = &p.note {
                if !n.is_empty() {
                    println!("      note: {n}");
                }
            }
        }
    }
}

// ------------------------------------------------------------------ terminal menu

fn choose_game<'a>(recipes: &'a [Recipe], title: &str) -> Option<&'a Recipe> {
    loop {
        println!("\n{title}");
        for (i, g) in recipes.iter().enumerate() {
            println!(" {}) {}", i + 1, g.name);
        }
        println!(" 0) Back");
        let s = ask("Game: ");
        if s == "0" {
            return None;
        }
        if let Ok(n) = s.parse::<usize>() {
            if n >= 1 && n <= recipes.len() {
                return Some(&recipes[n - 1]);
            }
        }
        println!("Enter a number from the list.");
    }
}

fn choose_patch(game: &Recipe) -> Option<&Patch> {
    let patches = &game.patches;
    if patches.is_empty() {
        println!("{} has no patches yet. Build one in the window (Share), then publish it.", game.name);
        return None;
    }
    if patches.len() == 1 {
        return Some(&patches[0]);
    }
    loop {
        println!("\nPatch for {}:", game.name);
        for (i, p) in patches.iter().enumerate() {
            println!(" {}) {}  ({})", i + 1, p.name, patch_source_label(p));
        }
        println!(" 0) Back");
        let s = ask("Patch: ");
        if s == "0" {
            return None;
        }
        if let Ok(n) = s.parse::<usize>() {
            if n >= 1 && n <= patches.len() {
                return Some(&patches[n - 1]);
            }
        }
    }
}

fn ask_install(game: &Recipe) -> Option<String> {
    let default = steam::default_install(game);
    loop {
        let hint = if default.is_empty() {
            String::new()
        } else {
            format!(" [{default}]")
        };
        let mut s = clean_path(&ask(&format!("Install folder (0 = back){hint}: ")));
        if s == "0" || s == "b" || s == "back" {
            return None;
        }
        if s.is_empty() && !default.is_empty() {
            s = default.clone();
        }
        if s.is_empty() {
            println!("Enter a folder.");
            continue;
        }
        if !Path::new(&s).is_dir() {
            println!("Folder not found: {s}");
            continue;
        }
        if recipe::find_child(Path::new(&s), &game.exe).is_none() {
            println!("No {} in that folder.", game.exe);
            if !confirm("Use the folder anyway? [y/N] ", false) {
                continue;
            }
        }
        return Some(recipe::abspath(Path::new(&s)).to_string_lossy().into_owned());
    }
}

fn ask_source(patch: &Patch) -> Option<String> {
    let default = patch_default_source(patch).unwrap_or_default();
    let cd_dir = source_for_patch(patch).cd_dir.clone().unwrap_or_default();
    loop {
        println!("\nSource: an ISO file, or a CD drive such as D: or D:/");
        let hint = if default.is_empty() {
            String::new()
        } else {
            format!(" [{default}]")
        };
        let mut s = clean_path(&ask(&format!("ISO or CD drive (0 = back){hint}: ")));
        if s == "0" || s == "b" || s == "back" {
            return None;
        }
        if s.is_empty() && !default.is_empty() {
            s = default.clone();
        }
        if s.is_empty() {
            println!("Enter a path.");
            continue;
        }
        match source::open_source(&s, &cd_dir) {
            Ok(mut tree) => {
                tree.close();
                return Some(s);
            }
            Err(e) => {
                println!("Error: {e}");
                continue;
            }
        }
    }
}

fn menu_apply(recipes: &[Recipe], home: &Path) -> Result<()> {
    let game = match choose_game(recipes, "Patch which game?") {
        Some(g) => g,
        None => return Ok(()),
    };
    let patch = match choose_patch(game) {
        Some(p) => p,
        None => return Ok(()),
    };
    let install = match ask_install(game) {
        Some(i) => i,
        None => return Ok(()),
    };
    let mut source_arg: Option<String> = None;
    if patch_needs_source(patch) {
        source_arg = ask_source(patch);
        if source_arg.is_none() {
            return Ok(());
        }
    }
    let install_path = Path::new(&install);
    let mut log = |s: &str| println!("{s}");
    let mut jobs = ops::prepare_jobs(install_path, patch, source_arg.as_deref(), &mut log, home)?;
    let c = ops::plan_totals(&jobs);
    println!("\nGame:        {}", game.name);
    println!("Patch:       {}", patch.name);
    for line in ops::job_summary_lines(install_path, &jobs) {
        println!("{line}");
    }
    if c.overwrite > 0 {
        println!("Overwritten files are backed up first and can be restored with Undo.");
    }
    if let Some(n) = &patch.note {
        if !n.is_empty() {
            println!("Note:        {n}");
        }
    }
    if !confirm("\nApply this patch? [y/N] ", false) {
        println!("Cancelled.");
        ops::close_jobs(&mut jobs);
        return Ok(());
    }
    let res = ops::apply_jobs(install_path, game, &mut jobs);
    ops::close_jobs(&mut jobs);
    let res = res?;
    println!(
        "Done: {} added, {} overwritten, {} already identical.",
        res.new, res.overwrite, res.same
    );
    println!("To remove it later, use Undo.");
    Ok(())
}

fn menu_undo(recipes: &[Recipe]) -> Result<()> {
    let game = match choose_game(recipes, "Undo a patch for which game?") {
        Some(g) => g,
        None => return Ok(()),
    };
    let install = match ask_install(game) {
        Some(i) => i,
        None => return Ok(()),
    };
    let install_path = Path::new(&install);
    let state = State::new(install_path);
    let manifest = state.load()?;
    let recorded: Vec<String> = manifest
        .games
        .get(&game.id)
        .map(|g| g.patches.keys().cloned().collect())
        .unwrap_or_default();
    if recorded.is_empty() {
        println!("No JackPatch patch is recorded for this install folder.");
        return Ok(());
    }
    let mut by_id: HashMap<String, &Patch> = HashMap::new();
    for p in &game.patches {
        for (pid, _) in patch_steps(p) {
            by_id.insert(pid, p);
        }
    }
    let chosen = if recorded.len() == 1 {
        recorded[0].clone()
    } else {
        loop {
            println!("\nUndo which patch?");
            for (i, pid) in recorded.iter().enumerate() {
                let pname = by_id.get(pid).map(|p| p.name.clone()).unwrap_or_else(|| pid.clone());
                println!(" {}) {}", i + 1, pname);
            }
            println!(" 0) Back");
            let s = ask("Patch: ");
            if s == "0" {
                return Ok(());
            }
            if let Ok(n) = s.parse::<usize>() {
                if n >= 1 && n <= recorded.len() {
                    break recorded[n - 1].clone();
                }
            }
            println!("Enter a number from the list.");
        }
    };
    let patch: Patch = match by_id.get(&chosen) {
        Some(p) => (*p).clone(),
        None => {
            let dest = manifest
                .games
                .get(&game.id)
                .and_then(|g| g.patches.get(&chosen))
                .map(|r| r.dest.clone())
                .unwrap_or_default();
            Patch {
                id: chosen.clone(),
                name: chosen.clone(),
                kind: "missing".to_string(),
                dest: Some(dest),
                ..Default::default()
            }
        }
    };
    let recs = ops::patch_records(&manifest, game, &patch);
    println!("\nGame:        {}", game.name);
    println!("Patch:       {}", patch.name);
    println!(
        "Files:       {} added (will be deleted), {} overwritten (will be restored)",
        recs.iter().map(|(_, r)| r.added.len()).sum::<usize>(),
        recs.iter().map(|(_, r)| r.overwritten.len()).sum::<usize>()
    );
    if !confirm("\nUndo this patch? [y/N] ", false) {
        println!("Cancelled.");
        return Ok(());
    }
    let res = ops::undo_patch(install_path, game, &patch)?;
    println!(
        "Done: deleted {}, restored {}, already missing {}.",
        res.delete, res.restore, res.missing
    );
    Ok(())
}

fn interactive(recipes: &[Recipe], home: &Path) -> ! {
    loop {
        println!("\n=== JackPatch ===");
        println!(" 1) Patch a game");
        println!(" 2) Undo a patch");
        println!(" 3) List games");
        println!(" 0) Quit");
        let choice = ask("Choose: ");
        let r: Result<()> = match choice.as_str() {
            "1" => menu_apply(recipes, home),
            "2" => menu_undo(recipes),
            "3" => {
                print_recipe_list(recipes);
                Ok(())
            }
            "0" | "q" | "quit" => std::process::exit(0),
            _ => {
                println!("Enter a number from the list.");
                Ok(())
            }
        };
        if let Err(e) = r {
            println!("Error: {e}");
        }
    }
}

// ------------------------------------------------------------------ CLI

struct ApplyArgs {
    game: String,
    patch: Option<String>,
    dir: Option<String>,
    source: Option<String>,
    yes: bool,
}

fn parse_apply_args(args: &[String]) -> Result<ApplyArgs> {
    let mut out = ApplyArgs {
        game: String::new(),
        patch: None,
        dir: None,
        source: None,
        yes: false,
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--patch" | "--dir" | "--source" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| PatchError(format!("{a} needs a value")))?
                    .clone();
                match a {
                    "--patch" => out.patch = Some(v),
                    "--dir" => out.dir = Some(v),
                    _ => out.source = Some(v),
                }
            }
            "--yes" | "-y" => out.yes = true,
            s if s.starts_with('-') => bail!("unknown option \"{s}\""),
            s => {
                if out.game.is_empty() {
                    out.game = s.to_string();
                } else {
                    bail!("unexpected argument \"{s}\"");
                }
            }
        }
        i += 1;
    }
    if out.game.is_empty() {
        bail!("apply needs a game id (see: list)");
    }
    Ok(out)
}

fn parse_undo_args(args: &[String]) -> Result<(String, Option<String>, Option<String>, bool)> {
    let mut game = String::new();
    let mut patch = None;
    let mut dir = None;
    let mut yes = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--patch" | "--dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| PatchError(format!("{a} needs a value")))?
                    .clone();
                if a == "--patch" {
                    patch = Some(v);
                } else {
                    dir = Some(v);
                }
            }
            "--yes" | "-y" => yes = true,
            s if s.starts_with('-') => bail!("unknown option \"{s}\""),
            s => {
                if game.is_empty() {
                    game = s.to_string();
                } else {
                    bail!("unexpected argument \"{s}\"");
                }
            }
        }
        i += 1;
    }
    if game.is_empty() {
        bail!("undo needs a game id (see: list)");
    }
    Ok((game, patch, dir, yes))
}

fn pick_install(game: &Recipe, dir: Option<String>) -> Result<String> {
    let install = match dir {
        Some(d) if !d.is_empty() => d,
        _ => {
            let d = steam::default_install(game);
            if d.is_empty() {
                bail!("no install folder given (use --dir)");
            }
            d
        }
    };
    Ok(install)
}

fn cmd_apply(recipes: &[Recipe], args: &[String], home: &Path) -> Result<i32> {
    let a = parse_apply_args(args)?;
    let game = find_game(recipes, &a.game)?;
    let patch = find_patch(game, a.patch.as_deref())?;
    let install = pick_install(game, a.dir)?;
    steam::check_install(game, &install)?;
    let mut source_arg: Option<String> = None;
    if patch_needs_source(patch) {
        let s = a
            .source
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| patch_default_source(patch));
        source_arg = Some(s.ok_or_else(|| PatchError("no source given (use --source)".into()))?);
    }
    let install_path = Path::new(&install);
    let mut log = |s: &str| println!("{s}");
    let mut jobs = ops::prepare_jobs(install_path, patch, source_arg.as_deref(), &mut log, home)?;
    let out: Result<()> = (|| {
        let c = ops::plan_totals(&jobs);
        println!("Game:        {}", game.name);
        println!("Patch:       {}", patch.name);
        for line in ops::job_summary_lines(install_path, &jobs) {
            println!("{line}");
        }
        if c.overwrite > 0 {
            println!("Overwritten files are backed up first; \"undo\" restores them.");
        }
        if let Some(n) = &patch.note {
            if !n.is_empty() {
                println!("Note:        {n}");
            }
        }
        if !a.yes && !confirm("Apply this patch? [y/N] ", false) {
            println!("Cancelled.");
            return Ok(());
        }
        let res = ops::apply_jobs(install_path, game, &mut jobs)?;
        println!(
            "Done: {} added, {} overwritten, {} already identical.",
            res.new, res.overwrite, res.same
        );
        Ok(())
    })();
    ops::close_jobs(&mut jobs);
    out.map(|_| 0)
}

fn cmd_undo(recipes: &[Recipe], args: &[String]) -> Result<i32> {
    let (game_id, patch_id, dir, yes) = parse_undo_args(args)?;
    let game = find_game(recipes, &game_id)?;
    let patch = find_patch(game, patch_id.as_deref())?;
    let install = pick_install(game, dir)?;
    let install_path = Path::new(&install);
    let manifest = State::new(install_path).load()?;
    let recs = ops::patch_records(&manifest, game, patch);
    if recs.is_empty() {
        bail!(
            "patch \"{}\" is not applied to this install (no record in manifest)",
            patch.id
        );
    }
    println!("Game:        {}", game.name);
    println!("Patch:       {}", patch.name);
    println!(
        "Files:       {} added (will be deleted), {} overwritten (will be restored)",
        recs.iter().map(|(_, r)| r.added.len()).sum::<usize>(),
        recs.iter().map(|(_, r)| r.overwritten.len()).sum::<usize>()
    );
    if !yes && !confirm("Undo this patch? [y/N] ", false) {
        println!("Cancelled.");
        return Ok(0);
    }
    let res = ops::undo_patch(install_path, game, patch)?;
    println!(
        "Done: deleted {}, restored {}, already missing {}.",
        res.delete, res.restore, res.missing
    );
    Ok(0)
}

fn community_status(entry: &community::Entry, installed: &[community::Entry]) -> String {
    let ver = |v: &str| {
        if v.is_empty() {
            String::new()
        } else {
            format!(" v{v}")
        }
    };
    match installed.iter().find(|x| x.key == entry.key) {
        None => "not installed".to_string(),
        Some(x) if x.version == entry.version => format!("installed{}", ver(&x.version)),
        Some(x) => format!(
            "update available (installed{}, index{})",
            ver(&x.version),
            ver(&entry.version)
        ),
    }
}

fn has_files_overlay(p: &Patch) -> bool {
    p.kind == "files-overlay" || p.steps.iter().flatten().any(has_files_overlay)
}

fn print_community_entry(e: &community::Entry) {
    let mut who = String::new();
    if !e.author.is_empty() {
        who.push_str(&format!(" by {}", e.author));
    }
    if !e.version.is_empty() {
        who.push_str(&format!("  [v{}]", e.version));
    }
    println!("{} ({}){}", e.name, e.key, who);
    if !e.description.is_empty() {
        println!("  {}", e.description);
    }
    println!("  game: {} [{}]  exe: {}", e.recipe.name, e.recipe.id, e.recipe.exe);
    for p in &e.recipe.patches {
        println!("  patch: {} - {} ({})", p.id, p.name, patch_source_label(p));
        for line in patch_step_lines(p, "    ") {
            println!("{line}");
        }
        if let Some(n) = &p.note {
            if !n.is_empty() {
                println!("      note: {n}");
            }
        }
    }
}

fn cmd_community(args: &[String], home: &Path) -> Result<i32> {
    let usage_text = "community list [--url URL] [--api-key KEY] | community add <key> [--yes] | community remove <key> | community publish <recipe-file> --key KEY [--name NAME] [--author AUTHOR] [--version V] [--description TEXT] [--yes]";
    let mut action = String::new();
    let mut arg = String::new();
    let mut url: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut yes = false;
    let mut opt_key = String::new();
    let mut opt_name = String::new();
    let mut opt_author = String::new();
    let mut opt_version = String::new();
    let mut opt_desc = String::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--url" | "--api-key" | "--key" | "--name" | "--author" | "--version" | "--description" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| PatchError(format!("{a} needs a value")))?
                    .clone();
                match a {
                    "--url" => url = Some(v),
                    "--api-key" => api_key = Some(v),
                    "--key" => opt_key = v,
                    "--name" => opt_name = v,
                    "--author" => opt_author = v,
                    "--version" => opt_version = v,
                    _ => opt_desc = v,
                }
            }
            "--yes" | "-y" => yes = true,
            s if s.starts_with('-') => bail!("unknown option \"{s}\" ({usage_text})"),
            s => {
                if action.is_empty() {
                    action = s.to_string();
                } else if arg.is_empty() {
                    arg = s.to_string();
                } else {
                    bail!("unexpected argument \"{s}\"");
                }
            }
        }
        i += 1;
    }
    let (store_url, store_key) = community::store_config();
    let base = url.unwrap_or(store_url);
    let key_api = api_key.unwrap_or(store_key);
    match action.as_str() {
        "list" => {
            let mut log = |s: &str| println!("{s}");
            let sync = community::fetch_and_sync_from(home, &base, &key_api, &mut log)?;
            let (installed, bad) = community::installed(home);
            println!("Community store: {base}");
            println!("Community patches are not made by the JackPatch author; anyone can upload. Quality may vary.");
            if sync.entries.is_empty() {
                println!("No community patches are listed yet.");
            }
            for e in &sync.entries {
                println!();
                println!("{}  [{}]", e.name, community_status(e, &installed));
                let mut who = String::new();
                if !e.author.is_empty() {
                    who.push_str(&format!("by {}  ", e.author));
                }
                if !e.version.is_empty() {
                    who.push_str(&format!("v{}  ", e.version));
                }
                who.push_str(&format!("key: {}  game: {}", e.key, e.recipe.name));
                println!("  {who}");
                if !e.description.is_empty() {
                    println!("  {}", e.description);
                }
            }
            for n in &bad {
                println!("\nDamaged community file: community/{n} (remove it by hand or with: community remove)");
            }
            Ok(0)
        }
        "add" => {
            if arg.is_empty() {
                bail!("community add needs a patch key (see: community list)");
            }
            let mut log = |s: &str| println!("{s}");
            let sync = community::fetch_and_sync_from(home, &base, &key_api, &mut log)?;
            let key = arg;
            let entry = match sync.entries.iter().find(|e| e.key == key) {
                Some(e) => e,
                None => {
                    let keys: Vec<&str> = sync.entries.iter().map(|e| e.key.as_str()).collect();
                    let have = if keys.is_empty() {
                        "none".to_string()
                    } else {
                        keys.join(", ")
                    };
                    bail!("no community patch \"{key}\" in the store (listed: {have})");
                }
            };
            let (installed, _) = community::installed(home);
            println!("Community patch: {}\n", community_status(entry, &installed));
            println!("Reminder: community patches are not made by the JackPatch author; quality may vary.");
            print_community_entry(entry);
            if !yes && !confirm("\nAdd this community patch? [y/N] ", false) {
                println!("Cancelled.");
                return Ok(0);
            }
            let path = community::install_entry(home, entry)?;
            println!("Added. Saved to {}", path.display());
            println!("It is now in the list like any other patch (list, apply, the window).");
            Ok(0)
        }
        "remove" => {
            if arg.is_empty() {
                bail!("community remove needs a patch key");
            }
            if community::remove_entry(home, &arg)? {
                println!("Removed community patch \"{arg}\".");
            } else {
                println!("No community patch \"{arg}\" is installed.");
            }
            Ok(0)
        }
        "publish" => {
            if arg.is_empty() {
                bail!("community publish needs a recipe file or game id ({usage_text})");
            }
            let p = Path::new(&arg);
            let path = if p.is_file() {
                p.to_path_buf()
            } else {
                let in_recipes = home.join("recipes").join(format!("{arg}.json"));
                if in_recipes.is_file() {
                    in_recipes
                } else {
                    bail!("recipe file not found: {arg}");
                }
            };
            if opt_key.is_empty() {
                bail!("community publish needs --key KEY (lowercase letters, digits, - and _; choose one and keep it to update later)");
            }
            let recipe = community::recipe_from_file(&path)?;
            if !community::valid_key(&opt_key) {
                bail!("bad community patch key \"{}\" (use lowercase letters, digits, - and _)", opt_key);
            }
            let (installed, _) = community::installed(home);
            let token = match installed.iter().find(|e| e.key == opt_key) {
                Some(e) if !e.edit_token.is_empty() => e.edit_token.clone(),
                _ => community::new_edit_token(),
            };
            println!("Publishing to {base}");
            println!("Anyone will be able to see and add this patch. It is not checked by hand.\n");
            print_recipe_list(std::slice::from_ref(&recipe));
            if recipe.patches.iter().any(has_files_overlay) {
                println!("\nLocal folders of files-overlay patches are zipped and uploaded to the store; the shared patch then downloads them from the store link.");
            }
            if !yes && !confirm("\nPublish this patch? [y/N] ", false) {
                println!("Cancelled.");
                return Ok(0);
            }
            let mut log = |s: &str| println!("{s}");
            let entry = community::upload_entry_from_recipe(
                home,
                &base,
                &key_api,
                &opt_key,
                &opt_name,
                &opt_author,
                &opt_version,
                &opt_desc,
                &recipe,
                &mut log,
            )?;
            let status = community::publish_entry_to(&base, &key_api, &entry, &token)?;
            let mut local = entry.clone();
            local.edit_token = token;
            let saved = community::install_entry(home, &local)?;
            println!(
                "{}",
                if status == "updated" {
                    "Updated on the community store."
                } else {
                    "Added to the community store."
                }
            );
            println!("Saved locally to {}", saved.display());
            println!("Keep the edit token inside that file: it lets you publish updates for the same key.");
            Ok(0)
        }
        "" => bail!("community needs an action: {usage_text}"),
        other => bail!("unknown community action \"{other}\" ({usage_text})"),
    }
}

fn usage() -> String {
    format!(
        "JackPatch {VERSION} - data-only no-CD / hard-drive patches for disc-era games.\n\n\
Usage:\n  \
jackpatch                                  open the JackPatch window\n  \
jackpatch list                             list games and patches\n  \
jackpatch apply <game> [--patch ID] [--dir DIR] [--source PATH] [--yes]\n  \
jackpatch undo  <game> [--patch ID] [--dir DIR] [--yes]\n  \
jackpatch community list                   list the community store and update installed patches\n  \
jackpatch community add <key> [--yes]      download and add one\n  \
jackpatch community remove <key>           remove an added community patch\n  \
jackpatch community publish <recipe> --key KEY [--name N] [--author A] [--version V] [--description D]\n  \
jackpatch menu                             terminal menu instead of the window\n\n\
A recipe in recipes/<game>.json describes one game and its patches.\n\
Community publish zips and uploads the folders of files-overlay patches; they are\n\
shared as zip-overlay patches downloaded from the community store.\n\
Community patches are not made by the JackPatch author; anyone can upload them.\n\
Community patches are saved in community/<key>.json next to the exe.\n"
    )
}

fn run(args: &[String]) -> i32 {
    let home = home();
    match args.first().map(|s| s.as_str()) {
        None => {
            let recipes = match community::load_all(home) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Error: {e}");
                    return 1;
                }
            };
            if let Err(e) = gui::run(recipes.clone(), home.to_path_buf()) {
                eprintln!("Could not open the window: {e}");
                eprintln!("Using the terminal menu.");
                interactive(&recipes, home);
            }
            0
        }
        Some("-h") | Some("--help") | Some("help") => {
            print!("{}", usage());
            0
        }
        Some("-V") | Some("--version") => {
            println!("jackpatch {VERSION}");
            0
        }
        Some(cmd) => {
            let result: Result<i32> = (|| {
                let recipes = community::load_all(home)?;
                match cmd {
                    "list" => {
                        print_recipe_list(&recipes);
                        Ok(0)
                    }
                    "menu" => {
                        interactive(&recipes, home);
                    }
                    "apply" => cmd_apply(&recipes, &args[1..], home),
                    "undo" => cmd_undo(&recipes, &args[1..]),
                    "community" => cmd_community(&args[1..], home),
                    other => bail!("unknown command \"{other}\" (try: list, apply, undo, community, menu)"),
                }
            })();
            match result {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("Error: {e}");
                    1
                }
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}
