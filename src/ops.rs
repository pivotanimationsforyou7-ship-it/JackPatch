//! Plan, apply and undo: the same steps and log text as the Python JackPatch engine.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::bail;
use crate::err::Result;
use crate::recipe::{
    abspath, dest_path, norm_dest, patch_needs_source, patch_steps, rel_join, Patch, Recipe,
};
use crate::source::{open_patch_source, sha256_path, Tree, TreeEntry};
use crate::state::{GameRecord, Manifest, PatchRecord, State};
use crate::steam::path_normcase;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    New,
    Overwrite,
    Same,
}

pub struct PlanItem {
    pub entry: TreeEntry,
    pub target: PathBuf,
    pub rel: String,
    pub action: Action,
}

pub struct Job {
    /// The patch (or step) with `id` set to its manifest id (`patch` or `patch/step`).
    pub patch: Patch,
    pub tree: Box<dyn Tree>,
    pub plan: Vec<PlanItem>,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Counts {
    pub new: usize,
    pub overwrite: usize,
    pub same: usize,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct UndoCounts {
    pub delete: usize,
    pub restore: usize,
    pub missing: usize,
}

fn name_map<'a>(
    names: &'a mut HashMap<PathBuf, HashMap<String, String>>,
    d: &Path,
) -> &'a mut HashMap<String, String> {
    names.entry(d.to_path_buf()).or_insert_with(|| {
        let mut m = HashMap::new();
        if let Ok(rd) = fs::read_dir(d) {
            for ent in rd.flatten() {
                if let Ok(n) = ent.file_name().into_string() {
                    m.insert(n.to_lowercase(), n);
                }
            }
        }
        m
    })
}

pub fn build_plan(install: &Path, dest_rel: &str, tree: &mut dyn Tree) -> Result<Vec<PlanItem>> {
    let install = abspath(install);
    let dest_rel = norm_dest(Some(dest_rel));
    let dest = if dest_rel.is_empty() {
        install.clone()
    } else {
        rel_join(&install, &dest_rel)
    };
    let prefix = if dest_rel.is_empty() {
        String::new()
    } else {
        format!("{dest_rel}/")
    };
    let mut dir_names: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
    let mut plan: Vec<PlanItem> = Vec::new();
    let entries: Vec<TreeEntry> = tree.files().to_vec();
    for e in entries {
        let parts = &e.parts;
        if parts.is_empty() {
            continue;
        }
        for p in parts {
            if p.is_empty()
                || p == "."
                || p == ".."
                || p.chars()
                    .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            {
                bail!("unsafe name in source: {}", parts.join("/"));
            }
            if p.chars().count() > 200 {
                bail!("name too long in source: {}", parts.join("/"));
            }
        }
        let mut d = dest.clone();
        let mut out: Vec<String> = Vec::new();
        for p in &parts[..parts.len() - 1] {
            let low = p.to_lowercase();
            let actual = {
                let m = name_map(&mut dir_names, &d);
                match m.get(&low) {
                    Some(a) => a.clone(),
                    None => {
                        m.insert(low, p.clone());
                        p.clone()
                    }
                }
            };
            d = d.join(&actual);
            out.push(actual);
        }
        let last = parts.last().unwrap().clone();
        let low = last.to_lowercase();
        let existing = {
            let m = name_map(&mut dir_names, &d);
            m.get(&low).cloned()
        };
        let (target, rel, action) = match existing {
            Some(ex) => {
                let target = d.join(&ex);
                if !target.is_file() {
                    bail!("cannot write file, a folder has that name: {}", target.display());
                }
                let mut all = out.clone();
                all.push(ex);
                let rel = format!("{prefix}{}", all.join("/"));
                let same = fs::metadata(&target).map(|m| m.len()).unwrap_or(u64::MAX) == e.size
                    && tree.sha256(&e)? == sha256_path(&target)?;
                if same {
                    (target, rel, Action::Same)
                } else {
                    (target, rel, Action::Overwrite)
                }
            }
            None => {
                {
                    let m = name_map(&mut dir_names, &d);
                    m.insert(low, last.clone());
                }
                let target = d.join(&last);
                let mut all = out.clone();
                all.push(last.clone());
                let rel = format!("{prefix}{}", all.join("/"));
                (target, rel, Action::New)
            }
        };
        plan.push(PlanItem {
            entry: e,
            target,
            rel,
            action,
        });
    }
    Ok(plan)
}

pub fn summarize_plan(plan: &[PlanItem]) -> Counts {
    let mut c = Counts::default();
    for it in plan {
        match it.action {
            Action::New => c.new += 1,
            Action::Overwrite => c.overwrite += 1,
            Action::Same => c.same += 1,
        }
    }
    c
}

pub fn close_jobs(jobs: &mut [Job]) {
    for j in jobs {
        j.tree.close();
    }
}

/// Open every step (one for a plain patch): list of jobs with their plans.
pub fn prepare_jobs(
    install: &Path,
    patch: &Patch,
    source: Option<&str>,
    log: &mut dyn FnMut(&str),
    home: &Path,
) -> Result<Vec<Job>> {
    let mut jobs: Vec<Job> = Vec::new();
    for (pid, step) in patch_steps(patch) {
        let mut sub = step.clone();
        sub.id = pid;
        let src = if patch_needs_source(step) { source } else { None };
        let mut tree = match open_patch_source(step, src, log, Some(install), home) {
            Ok(t) => t,
            Err(e) => {
                close_jobs(&mut jobs);
                return Err(e);
            }
        };
        let plan = match build_plan(install, step.dest.as_deref().unwrap_or("."), tree.as_mut()) {
            Ok(p) => p,
            Err(e) => {
                tree.close();
                close_jobs(&mut jobs);
                return Err(e);
            }
        };
        jobs.push(Job {
            patch: sub,
            tree,
            plan,
        });
    }
    Ok(jobs)
}

pub fn plan_totals(jobs: &[Job]) -> Counts {
    let mut total = Counts::default();
    for j in jobs {
        let c = summarize_plan(&j.plan);
        total.new += c.new;
        total.overwrite += c.overwrite;
        total.same += c.same;
    }
    total
}

pub fn apply_jobs(install: &Path, game: &Recipe, jobs: &mut [Job]) -> Result<Counts> {
    let mut total = Counts::default();
    for j in jobs.iter_mut() {
        // Steps that edit an installed file must be prepared from the file as it is
        // now, so two edits of the same file in one steps patch add up.
        if j.patch.kind == "class-const" || j.patch.kind == "file-bytes" {
            j.tree.close();
            let mut nolog = |_: &str| {};
            let mut tree = open_patch_source(
                &j.patch,
                None,
                &mut nolog,
                Some(install),
                Path::new("."),
            )?;
            j.plan = build_plan(
                install,
                j.patch.dest.as_deref().unwrap_or("."),
                tree.as_mut(),
            )?;
            j.tree = tree;
        }
        let res = apply_plan(install, game, &j.patch, &j.plan, j.tree.as_mut())?;
        total.new += res.new;
        total.overwrite += res.overwrite;
        total.same += res.same;
    }
    Ok(total)
}

/// Plan lines shown by the CLI, the menu and the window.
pub fn job_summary_lines(install: &Path, jobs: &[Job]) -> Vec<String> {
    let mut lines = Vec::new();
    let many = jobs.len() > 1;
    for j in jobs {
        let c = summarize_plan(&j.plan);
        let sub = &j.patch;
        let dest = dest_path(install, sub);
        if many {
            let short = sub.id.rsplit('/').next().unwrap_or(&sub.id);
            lines.push(format!("Step {short}: {}", j.tree.describe()));
            lines.push(format!(
                "  into {}: {} new, {} overwritten, {} already identical",
                dest.display(),
                c.new,
                c.overwrite,
                c.same
            ));
        } else {
            lines.push(format!("Source:      {}", j.tree.describe()));
            lines.push(format!("Destination: {}", dest.display()));
            lines.push(format!(
                "Files:       {} new, {} overwritten, {} already identical",
                c.new, c.overwrite, c.same
            ));
        }
    }
    lines
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", p.to_string_lossy()))
}

pub fn apply_plan(
    install: &Path,
    game: &Recipe,
    patch: &Patch,
    plan: &[PlanItem],
    tree: &mut dyn Tree,
) -> Result<Counts> {
    let install = abspath(install);
    let state = State::new(&install);
    let mut manifest = state.load()?;
    let g = manifest.games.entry(game.id.clone()).or_insert_with(|| GameRecord {
        name: game.name.clone(),
        ..Default::default()
    });
    let rec = g.patches.entry(patch.id.clone()).or_insert_with(|| PatchRecord {
        dest: norm_dest(patch.dest.as_deref()),
        ..Default::default()
    });
    let mut added: BTreeSet<String> = rec.added.iter().cloned().collect();
    let mut overwritten: BTreeSet<String> = rec.overwritten.iter().cloned().collect();
    let mut counts = Counts::default();
    for item in plan {
        match item.action {
            Action::Same => {
                counts.same += 1;
                continue;
            }
            Action::New => counts.new += 1,
            Action::Overwrite => counts.overwrite += 1,
        }
        let target = &item.target;
        let rel = &item.rel;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        if item.action == Action::Overwrite {
            let bpath = state.backup_path(&game.id, &patch.id, rel);
            if !bpath.is_file() {
                if let Some(parent) = bpath.parent() {
                    fs::create_dir_all(parent)?;
                }
                let tmp_b = with_suffix(&bpath, ".tmp");
                fs::copy(target, &tmp_b)?;
                fs::rename(&tmp_b, &bpath)?;
            }
            overwritten.insert(rel.clone());
            added.remove(rel);
        } else {
            added.insert(rel.clone());
            overwritten.remove(rel);
        }
        let tmp = with_suffix(target, ".jackpatch.tmp");
        let write_res: Result<()> = (|| {
            let mut out = fs::File::create(&tmp)?;
            tree.copy_to(&item.entry, &mut out)?;
            out.flush()?;
            drop(out);
            let sz = fs::metadata(&tmp)?.len();
            if sz != item.entry.size {
                bail!("size mismatch while writing {}", target.display());
            }
            fs::rename(&tmp, target)?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }
    rec.added = added.into_iter().collect();
    rec.overwritten = overwritten.into_iter().collect();
    rec.applied = Some(chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string());
    state.save(&manifest)?;
    Ok(counts)
}

/// [(manifest id, record)] of the applied steps of a patch.
pub fn patch_records<'a>(
    manifest: &'a Manifest,
    game: &Recipe,
    patch: &Patch,
) -> Vec<(String, &'a PatchRecord)> {
    let mut out = Vec::new();
    if let Some(g) = manifest.games.get(&game.id) {
        for (pid, _) in patch_steps(patch) {
            if let Some(r) = g.patches.get(&pid) {
                out.push((pid, r));
            }
        }
    }
    out
}

pub fn undo_patch(install: &Path, game: &Recipe, patch: &Patch) -> Result<UndoCounts> {
    let manifest = State::new(install).load()?;
    let recs = patch_records(&manifest, game, patch);
    if recs.is_empty() {
        bail!(
            "patch \"{}\" is not applied to this install (no record in manifest)",
            patch.id
        );
    }
    let done: Vec<String> = recs.iter().map(|(pid, _)| pid.clone()).collect();
    let mut total = UndoCounts::default();
    let mut steps = patch_steps(patch);
    steps.reverse();
    for (pid, step) in steps {
        if !done.contains(&pid) {
            continue;
        }
        let mut sub = step.clone();
        sub.id = pid;
        let res = undo_one(install, game, &sub)?;
        total.delete += res.delete;
        total.restore += res.restore;
        total.missing += res.missing;
    }
    Ok(total)
}

fn undo_one(install: &Path, game: &Recipe, patch: &Patch) -> Result<UndoCounts> {
    let install = abspath(install);
    let state = State::new(&install);
    let mut manifest = state.load()?;
    let rec = manifest
        .games
        .get(&game.id)
        .and_then(|g| g.patches.get(&patch.id))
        .cloned();
    let rec = match rec {
        Some(r) => r,
        None => bail!(
            "patch \"{}\" is not applied to this install (no record in manifest)",
            patch.id
        ),
    };
    let mut res = UndoCounts::default();
    for rel in &rec.added {
        let p = rel_join(&install, rel);
        if p.is_file() {
            fs::remove_file(&p)?;
            res.delete += 1;
        } else {
            res.missing += 1;
        }
    }
    for rel in &rec.overwritten {
        let p = rel_join(&install, rel);
        let bpath = state.backup_path(&game.id, &patch.id, rel);
        if bpath.is_file() {
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = with_suffix(&p, ".jackpatch.tmp");
            fs::copy(&bpath, &tmp)?;
            fs::rename(&tmp, &p)?;
            res.restore += 1;
        } else {
            res.missing += 1;
        }
    }
    // remove folders that became empty; never remove the install or dest folder itself
    let dest_part = norm_dest(Some(rec.dest.as_str()));
    let dest_abs = if dest_part.is_empty() {
        path_normcase(&install)
    } else {
        path_normcase(&rel_join(&install, &dest_part))
    };
    let inst_nc = path_normcase(&install);
    let prefix = format!("{inst_nc}/");
    let mut dirs: Vec<PathBuf> = Vec::new();
    for rel in &rec.added {
        let mut cur = rel_join(&install, rel).parent().map(|p| p.to_path_buf());
        while let Some(d) = cur {
            let dnc = path_normcase(&d);
            if dnc == dest_abs || dnc == inst_nc || !dnc.starts_with(&prefix) {
                break;
            }
            if !dirs.contains(&d) {
                dirs.push(d.clone());
            }
            cur = d.parent().map(|p| p.to_path_buf());
        }
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = fs::remove_dir(&d);
    }
    let bdir = state.backup_root(&game.id, &patch.id);
    if bdir.is_dir() {
        let _ = fs::remove_dir_all(&bdir);
    }
    let _ = fs::remove_dir(state.root.join("backup").join(&game.id));
    let _ = fs::remove_dir(state.root.join("backup"));
    if let Some(g) = manifest.games.get_mut(&game.id) {
        g.patches.remove(&patch.id);
        if g.patches.is_empty() {
            manifest.games.remove(&game.id);
        }
    }
    state.save(&manifest)?;
    Ok(res)
}
