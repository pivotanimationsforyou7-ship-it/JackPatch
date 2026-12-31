//! egui window: choose game, patch, install folder and source; apply or undo in a worker thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use eframe::egui;

use crate::community;
use crate::ops;
use crate::recipe::{
    abspath, find_child, is_abs_path, patch_default_source, patch_needs_source,
    patch_steps, rel_join, validate_patch, Patch, Recipe,
};
use crate::state::State;
use crate::steam;

enum WorkerCmd {
    Apply {
        game: Recipe,
        patch: Patch,
        install: String,
        source: Option<String>,
    },
    Undo {
        game: Recipe,
        install: String,
    },
    CommunityFetch {
        url: String,
        api_key: String,
    },
    CommunityPublish {
        url: String,
        api_key: String,
        key: String,
        name: String,
        author: String,
        version: String,
        description: String,
        recipe: Recipe,
        token: String,
    },
}

enum UiEvent {
    Log(String),
    Ask { text: String, reply: Sender<bool> },
    Info(String),
    Error(String),
    Community(std::result::Result<community::Sync, String>),
    CommunityPublished(std::result::Result<String, String>),
    Done,
}

// ------------------------------------------------------------------ look

const ICON_PNG: &[u8] = include_bytes!("../../icon.png");

const BG: egui::Color32 = egui::Color32::from_rgb(0x14, 0x17, 0x1c);
const PANEL: egui::Color32 = egui::Color32::from_rgb(0x1c, 0x21, 0x29);
const PANEL_BORDER: egui::Color32 = egui::Color32::from_rgb(0x2c, 0x33, 0x3f);
const LOG_BG: egui::Color32 = egui::Color32::from_rgb(0x0d, 0x10, 0x14);
const TEXT: egui::Color32 = egui::Color32::from_rgb(0xe6, 0xe9, 0xee);
const WEAK: egui::Color32 = egui::Color32::from_rgb(0x97, 0xa1, 0xb0);
const WIDGET: egui::Color32 = egui::Color32::from_rgb(0x25, 0x2c, 0x37);
const WIDGET_HOVER: egui::Color32 = egui::Color32::from_rgb(0x30, 0x39, 0x47);
const WIDGET_ACTIVE: egui::Color32 = egui::Color32::from_rgb(0x3a, 0x45, 0x56);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0xf0, 0xa8, 0x3c);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(0xff, 0xbb, 0x55);
const ACCENT_ACTIVE: egui::Color32 = egui::Color32::from_rgb(0xd0, 0x8c, 0x28);
const ACCENT_DARK: egui::Color32 = egui::Color32::from_rgb(0x1b, 0x17, 0x0e);
const DANGER: egui::Color32 = egui::Color32::from_rgb(0xe5, 0x6b, 0x6b);

fn load_icon() -> Option<egui::IconData> {
    let decoder = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => bytes
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => bytes.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some(egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    })
}

fn apply_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.window_stroke = egui::Stroke::new(1.0_f32, PANEL_BORDER);
    v.window_rounding = egui::Rounding::same(10.0);
    v.extreme_bg_color = LOG_BG;
    v.faint_bg_color = egui::Color32::from_rgb(0x20, 0x26, 0x30);
    v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
    v.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = PANEL;
    w.noninteractive.weak_bg_fill = PANEL;
    w.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, PANEL_BORDER);
    w.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    w.inactive.bg_fill = WIDGET;
    w.inactive.weak_bg_fill = WIDGET;
    w.inactive.bg_stroke = egui::Stroke::new(1.0_f32, PANEL_BORDER);
    w.inactive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    w.inactive.rounding = egui::Rounding::same(6.0);
    w.hovered.bg_fill = WIDGET_HOVER;
    w.hovered.weak_bg_fill = WIDGET_HOVER;
    w.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    w.hovered.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    w.hovered.rounding = egui::Rounding::same(6.0);
    w.active.bg_fill = WIDGET_ACTIVE;
    w.active.weak_bg_fill = WIDGET_ACTIVE;
    w.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    w.active.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    w.active.rounding = egui::Rounding::same(6.0);
    w.open.bg_fill = WIDGET;
    w.open.weak_bg_fill = WIDGET;
    w.open.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    w.open.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    w.open.rounding = egui::Rounding::same(6.0);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(14.0, 6.0);
        s.spacing.interact_size.y = 30.0;
    });
}

fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    if !enabled {
        let btn = egui::Button::new(egui::RichText::new(text).strong().color(WEAK))
            .fill(WIDGET)
            .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER))
            .rounding(egui::Rounding::same(7.0))
            .min_size(egui::vec2(132.0, 36.0));
        return ui.add_enabled(false, btn).clicked();
    }
    ui.scope(|ui| {
        let w = &mut ui.style_mut().visuals.widgets;
        w.inactive.weak_bg_fill = ACCENT;
        w.inactive.bg_fill = ACCENT;
        w.hovered.weak_bg_fill = ACCENT_HOVER;
        w.hovered.bg_fill = ACCENT_HOVER;
        w.active.weak_bg_fill = ACCENT_ACTIVE;
        w.active.bg_fill = ACCENT_ACTIVE;
        ui.add(
            egui::Button::new(egui::RichText::new(text).strong().color(ACCENT_DARK))
                .rounding(egui::Rounding::same(7.0))
                .min_size(egui::vec2(132.0, 36.0)),
        )
    })
    .inner
    .clicked()
}

fn secondary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let mut btn = egui::Button::new(egui::RichText::new(text).color(if enabled { TEXT } else { WEAK }))
        .rounding(egui::Rounding::same(7.0))
        .min_size(egui::vec2(132.0, 36.0));
    if !enabled {
        btn = btn
            .fill(WIDGET)
            .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER));
    }
    ui.add_enabled(enabled, btn).clicked()
}

fn flat_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let mut btn = egui::Button::new(egui::RichText::new(text).color(if enabled { TEXT } else { WEAK }))
        .rounding(egui::Rounding::same(7.0))
        .min_size(egui::vec2(86.0, 30.0));
    if !enabled {
        btn = btn
            .fill(WIDGET)
            .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER));
    }
    ui.add_enabled(enabled, btn).clicked()
}

pub fn run(recipes: Vec<Recipe>, home: PathBuf) -> std::result::Result<(), String> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
    let (ev_tx, ev_rx) = mpsc::channel::<UiEvent>();
    let worker_home = home.clone();
    std::thread::spawn(move || worker_loop(cmd_rx, ev_tx, worker_home));
    let app = App::new(recipes, home, cmd_tx, ev_rx);
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([900.0, 680.0])
        .with_min_inner_size([720.0, 520.0])
        .with_app_id("jackpatch");
    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "JackPatch",
        options,
        Box::new(move |cc| {
            apply_style(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ worker

fn worker_loop(rx: Receiver<WorkerCmd>, tx: Sender<UiEvent>, home: PathBuf) {
    while let Ok(cmd) = rx.recv() {
        let ev = tx.clone();
        let home2 = home.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || match cmd {
            WorkerCmd::Apply {
                game,
                patch,
                install,
                source,
            } => do_apply(&ev, &home2, &game, &patch, &install, source.as_deref()),
            WorkerCmd::Undo { game, install } => do_undo(&ev, &game, &install),
            // Community calls run on their own thread, so a slow or offline store
            // never blocks applying or undoing a patch.
            WorkerCmd::CommunityFetch { url, api_key } => {
                let ev = ev.clone();
                let home = home2.clone();
                std::thread::spawn(move || {
                    let mut log = |s: &str| {
                        let _ = ev.send(UiEvent::Log(s.to_string()));
                    };
                    let res = community::fetch_and_sync_from(&home, &url, &api_key, &mut log)
                        .map_err(|e| e.to_string());
                    let _ = ev.send(UiEvent::Community(res));
                });
            }
            WorkerCmd::CommunityPublish {
                url,
                api_key,
                key,
                name,
                author,
                version,
                description,
                recipe,
                token,
            } => {
                let ev = ev.clone();
                let home = home2.clone();
                std::thread::spawn(move || {
                    let mut log = |s: &str| {
                        let _ = ev.send(UiEvent::Log(s.to_string()));
                    };
                    let res = (|| -> std::result::Result<String, String> {
                        let entry = community::upload_entry_from_recipe(
                            &home,
                            &url,
                            &api_key,
                            &key,
                            &name,
                            &author,
                            &version,
                            &description,
                            &recipe,
                            &mut log,
                        )
                        .map_err(|e| e.to_string())?;
                        let status = community::publish_entry_to(&url, &api_key, &entry, &token)
                            .map_err(|e| e.to_string())?;
                        let mut local = entry.clone();
                        local.edit_token = token;
                        community::install_entry(&home, &local).map_err(|e| e.to_string())?;
                        Ok(status)
                    })();
                    let _ = ev.send(UiEvent::CommunityPublished(res));
                });
            }
        }));
        if res.is_err() {
            let _ = tx.send(UiEvent::Log("Unexpected error in the patch worker.".to_string()));
            let _ = tx.send(UiEvent::Error("Unexpected error in the patch worker.".to_string()));
        }
        let _ = tx.send(UiEvent::Done);
    }
}

fn do_apply(
    tx: &Sender<UiEvent>,
    home: &Path,
    game: &Recipe,
    patch: &Patch,
    install: &str,
    source: Option<&str>,
) {
    let mut log = |s: &str| {
        let _ = tx.send(UiEvent::Log(s.to_string()));
    };
    let confirm = |text: &str| -> bool {
        let (rtx, rrx) = mpsc::channel::<bool>();
        if tx
            .send(UiEvent::Ask {
                text: text.to_string(),
                reply: rtx,
            })
            .is_err()
        {
            return false;
        }
        rrx.recv().unwrap_or(false)
    };
    let install_path = PathBuf::from(install);
    log("");
    log(&format!("Game:   {}", game.name));
    log(&format!("Patch:  {}", patch.name));
    if !install_path.is_dir() {
        let msg = format!("Install folder not found:\n{install}");
        log(&format!("Error: {msg}"));
        let _ = tx.send(UiEvent::Error(msg));
        return;
    }
    if find_child(&install_path, &game.exe).is_none()
        && !confirm(&format!(
            "This folder has no \"{}\".\nUse it anyway?",
            game.exe
        ))
    {
        log("Cancelled.");
        return;
    }
    let mut jobs = match ops::prepare_jobs(&install_path, patch, source, &mut log, home) {
        Ok(j) => j,
        Err(e) => {
            log(&format!("Error: {e}"));
            let _ = tx.send(UiEvent::Error(e.to_string()));
            return;
        }
    };
    let c = ops::plan_totals(&jobs);
    for line in ops::job_summary_lines(&install_path, &jobs) {
        log(&line);
    }
    let mut text = format!(
        "Apply \"{}\" to:\n{}\n\n{} new files, {} overwritten, {} already identical.",
        patch.name, install, c.new, c.overwrite, c.same
    );
    if c.overwrite > 0 {
        text.push_str("\n\nOverwritten files are backed up first and can be restored with Undo.");
    }
    if !confirm(&text) {
        log("Cancelled.");
        ops::close_jobs(&mut jobs);
        return;
    }
    let res = ops::apply_jobs(&install_path, game, &mut jobs);
    ops::close_jobs(&mut jobs);
    match res {
        Ok(r) => {
            log(&format!(
                "Done: {} added, {} overwritten, {} already identical.",
                r.new, r.overwrite, r.same
            ));
            let mut msg = format!(
                "Patch applied.\n\nAdded: {}\nOverwritten: {}\nAlready identical: {}",
                r.new, r.overwrite, r.same
            );
            if let Some(n) = &patch.note {
                if !n.is_empty() {
                    msg.push_str("\n\n");
                    msg.push_str(n);
                }
            }
            let _ = tx.send(UiEvent::Info(msg));
        }
        Err(e) => {
            log(&format!("Error: {e}"));
            let _ = tx.send(UiEvent::Error(e.to_string()));
        }
    }
}

fn do_undo(tx: &Sender<UiEvent>, game: &Recipe, install: &str) {
    let log = |s: &str| {
        let _ = tx.send(UiEvent::Log(s.to_string()));
    };
    let confirm = |text: &str| -> bool {
        let (rtx, rrx) = mpsc::channel::<bool>();
        if tx
            .send(UiEvent::Ask {
                text: text.to_string(),
                reply: rtx,
            })
            .is_err()
        {
            return false;
        }
        rrx.recv().unwrap_or(false)
    };
    let install_path = PathBuf::from(install);
    let state = State::new(&install_path);
    let manifest = match state.load() {
        Ok(m) => m,
        Err(e) => {
            log(&format!("Error: {e}"));
            let _ = tx.send(UiEvent::Error(e.to_string()));
            return;
        }
    };
    let g = manifest.games.get(&game.id);
    let recorded: Vec<String> = g
        .map(|g| g.patches.keys().cloned().collect())
        .unwrap_or_default();
    if recorded.is_empty() {
        let _ = tx.send(UiEvent::Info(
            "No JackPatch patch is recorded for this game in that folder.".to_string(),
        ));
        return;
    }
    let mut by_id: HashMap<String, Patch> = HashMap::new();
    for p in &game.patches {
        for (pid, _) in patch_steps(p) {
            by_id.insert(pid, p.clone());
        }
    }
    let mut jobs: Vec<Patch> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for pid in &recorded {
        let rec = &g.unwrap().patches[pid];
        let patch = match by_id.get(pid) {
            Some(p) => p.clone(),
            None => Patch {
                id: pid.clone(),
                name: pid.clone(),
                kind: "missing".to_string(),
                dest: Some(rec.dest.clone()),
                ..Default::default()
            },
        };
        if jobs.iter().any(|j| j.id == patch.id) {
            continue;
        }
        let recs = ops::patch_records(&manifest, game, &patch);
        let added: usize = recs.iter().map(|(_, r)| r.added.len()).sum();
        let over: usize = recs.iter().map(|(_, r)| r.overwritten.len()).sum();
        lines.push(format!(
            "- {}: delete {} added files, restore {} overwritten files",
            patch.name, added, over
        ));
        jobs.push(patch);
    }
    let text = format!("Undo these patches for:\n{install}\n\n{}", lines.join("\n"));
    if !confirm(&text) {
        return;
    }
    log("");
    log(&format!("Undo for {} in {}", game.name, install));
    let mut totals = ops::UndoCounts::default();
    for patch in &jobs {
        match ops::undo_patch(&install_path, game, patch) {
            Ok(res) => {
                totals.delete += res.delete;
                totals.restore += res.restore;
                totals.missing += res.missing;
                log(&format!(
                    "Undone \"{}\": deleted {}, restored {}, already missing {}.",
                    patch.name, res.delete, res.restore, res.missing
                ));
            }
            Err(e) => {
                log(&format!("Error: {e}"));
                let _ = tx.send(UiEvent::Error(e.to_string()));
                return;
            }
        }
    }
    let msg = format!(
        "Undo done.\n\nFiles deleted: {}\nFiles restored: {}\nAlready missing: {}",
        totals.delete, totals.restore, totals.missing
    );
    let _ = tx.send(UiEvent::Info(msg));
}

// ------------------------------------------------------------------ window

/// Patch types that the Share form can build in the window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BuildKind {
    FilesFolder,
    ZipFile,
    ZipUrl,
    CopyTree,
    ClassConst,
    FileBytes,
}

impl BuildKind {
    const ALL: [BuildKind; 6] = [
        BuildKind::FilesFolder,
        BuildKind::ZipFile,
        BuildKind::ZipUrl,
        BuildKind::CopyTree,
        BuildKind::ClassConst,
        BuildKind::FileBytes,
    ];

    fn label(self) -> &'static str {
        match self {
            BuildKind::FilesFolder => "Copy files from a folder (files-overlay)",
            BuildKind::ZipFile => "Upload a ZIP file (zip-overlay)",
            BuildKind::ZipUrl => "Download a ZIP from a URL (zip-overlay)",
            BuildKind::CopyTree => "Copy from a CD / ISO folder (copy-tree)",
            BuildKind::ClassConst => "Change a string in a Java class (class-const)",
            BuildKind::FileBytes => "Change bytes in a file (file-bytes)",
        }
    }

    fn default_id(self) -> &'static str {
        match self {
            BuildKind::FilesFolder | BuildKind::ZipFile | BuildKind::ZipUrl => "files",
            BuildKind::CopyTree => "copy-cd",
            BuildKind::ClassConst => "class-const",
            BuildKind::FileBytes => "bytes",
        }
    }
}

/// Lowercase id made from a name (letters, digits and single `-`), at most 64 characters.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let s = out.trim_matches('-').to_string();
    if s.len() > 64 {
        s[..64].trim_end_matches('-').to_string()
    } else {
        s
    }
}

/// RVA / offset typed in the window: decimal, or hex with `0x`.
fn parse_loc(s: &str) -> std::result::Result<u64, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("enter the RVA or offset (for example 0x7475)".to_string());
    }
    let r = if let Some(rest) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(rest, 16)
    } else {
        t.parse::<u64>()
    };
    r.map_err(|_| format!("bad RVA / offset \"{t}\" (use a number like 0x7475 or 1900)"))
}

fn browse_start(cur: &str, home: &Path) -> PathBuf {
    let c = clean(cur);
    let p = Path::new(&c);
    let start = if p.is_dir() {
        p.to_path_buf()
    } else {
        p.parent().map(|x| x.to_path_buf()).unwrap_or_default()
    };
    if start.is_dir() {
        start
    } else {
        home.to_path_buf()
    }
}

struct App {
    icon: Option<egui::TextureHandle>,
    recipes: Vec<Recipe>,
    home: PathBuf,
    game_idx: usize,
    patch_idx: usize,
    install: String,
    source: String,
    info: String,
    source_label: String,
    source_editable: bool,
    source_browsable: bool,
    log: String,
    busy: bool,
    cmd_tx: Sender<WorkerCmd>,
    ev_rx: Receiver<UiEvent>,
    pending_confirm: Option<(String, Sender<bool>)>,
    pending_message: Option<(String, bool)>,
    show_community: bool,
    community_url: String,
    community_api_key: String,
    community_loading: bool,
    community_entries: Option<Vec<community::Entry>>,
    community_installed: Vec<community::Entry>,
    community_msg: String,
    show_upload: bool,
    upload_key: String,
    upload_name: String,
    upload_author: String,
    upload_version: String,
    upload_desc: String,
    upload_recipe: usize,
    upload_recipes: Vec<(String, PathBuf)>,
    // Share form: build a new patch in the window.
    upload_build: bool,
    build_kind: BuildKind,
    build_game_idx: usize,
    build_game_name: String,
    build_game_id: String,
    build_exe: String,
    build_patch_id: String,
    build_patch_name: String,
    build_source: String,
    build_dest: String,
    build_dat: String,
    build_class: String,
    build_find: String,
    build_replace: String,
    build_file: String,
    build_where: usize,
    build_loc: String,
}

fn clean(text: &str) -> String {
    let s = text.trim();
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 && chars[0] == chars[chars.len() - 1] && (chars[0] == '"' || chars[0] == '\'') {
        return chars[1..chars.len() - 1].iter().collect::<String>().trim().to_string();
    }
    s.to_string()
}

impl App {
    fn new(
        recipes: Vec<Recipe>,
        home: PathBuf,
        cmd_tx: Sender<WorkerCmd>,
        ev_rx: Receiver<UiEvent>,
    ) -> App {
        let (installed, _) = community::installed(&home);
        let (community_url, community_api_key) = community::store_config();
        let mut upload_recipes: Vec<(String, PathBuf)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(home.join("recipes")) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
                {
                    let stem = p
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    upload_recipes.push((stem, p));
                }
            }
        }
        upload_recipes.sort_by(|a, b| a.0.cmp(&b.0));
        let mut app = App {
            icon: None,
            recipes,
            home,
            game_idx: 0,
            patch_idx: 0,
            install: String::new(),
            source: String::new(),
            info: String::new(),
            source_label: "ISO / CD drive:".to_string(),
            source_editable: true,
            source_browsable: true,
            log: String::new(),
            busy: false,
            cmd_tx,
            ev_rx,
            pending_confirm: None,
            pending_message: None,
            show_community: false,
            community_url,
            community_api_key,
            community_loading: false,
            community_entries: None,
            community_installed: installed,
            community_msg: String::new(),
            show_upload: false,
            upload_key: String::new(),
            upload_name: String::new(),
            upload_author: String::new(),
            upload_version: String::new(),
            upload_desc: String::new(),
            upload_recipe: 0,
            upload_recipes,
            upload_build: true,
            build_kind: BuildKind::FilesFolder,
            build_game_idx: 0,
            build_game_name: String::new(),
            build_game_id: String::new(),
            build_exe: String::new(),
            build_patch_id: String::new(),
            build_patch_name: String::new(),
            build_source: String::new(),
            build_dest: ".".to_string(),
            build_dat: String::new(),
            build_class: String::new(),
            build_find: String::new(),
            build_replace: String::new(),
            build_file: String::new(),
            build_where: 0,
            build_loc: String::new(),
        };
        app.push_log("JackPatch ready. Choose a game, install folder and patch, then click Apply patch.");
        app.on_game_changed();
        // Check the community store and update installed community patches on start.
        app.fetch_community();
        app
    }

    fn game(&self) -> Option<&Recipe> {
        self.recipes.get(self.game_idx)
    }

    fn game_name(&self) -> String {
        self.game().map(|g| g.name.clone()).unwrap_or_default()
    }

    fn current_game(&self) -> Option<Recipe> {
        self.game().cloned()
    }

    fn patch(&self) -> Option<Patch> {
        self.game().and_then(|g| g.patches.get(self.patch_idx)).cloned()
    }

    fn patch_name(&self) -> String {
        self.patch().map(|p| p.name.clone()).unwrap_or_default()
    }

    fn push_log(&mut self, text: &str) {
        self.log.push_str(text);
        self.log.push('\n');
    }

    fn on_game_changed(&mut self) {
        self.patch_idx = 0;
        self.on_patch_changed();
        self.install = self.game().map(steam::default_install).unwrap_or_default();
    }

    fn on_patch_changed(&mut self) {
        let patch = match self.patch() {
            Some(p) => p,
            None => {
                self.source.clear();
                self.source_label = "Patch:".to_string();
                self.source_editable = false;
                self.source_browsable = false;
                self.info = "This game has no patches yet. Open Share and use Build a patch here to add one.".to_string();
                return;
            }
        };
        if patch_needs_source(&patch) {
            self.source_label = "ISO / CD drive:".to_string();
            self.source_editable = true;
            self.source_browsable = true;
            self.source = patch_default_source(&patch).unwrap_or_default();
            self.info = if patch.kind == "copy-tree" {
                format!(
                    "Copies the CD folder \"{}\" into the install folder and leaves every EXE unchanged.",
                    patch.cd_dir.as_deref().unwrap_or("")
                )
            } else {
                "Copies the CD data into the install folder and edits a string constant in a Java data file of the game. No EXE is changed; files it replaces are backed up first.".to_string()
            };
        } else if patch.kind == "zip-overlay" {
            self.source_label = "Download:".to_string();
            self.source_editable = false;
            self.source_browsable = false;
            self.source = patch.url.clone().unwrap_or_default();
            self.info = "Downloads the ZIP from the URL above and copies its files over the install folder. Files it replaces are backed up first.".to_string();
        } else {
            self.source_editable = false;
            self.source_browsable = false;
            if patch.kind == "files-overlay" {
                let src = patch.from_dir.clone().unwrap_or_default().replace('\\', "/");
                let shown = if is_abs_path(&src) {
                    PathBuf::from(&src)
                } else {
                    rel_join(&self.home, &src)
                };
                self.source_label = "Files:".to_string();
                self.source = shown.to_string_lossy().into_owned();
                self.info = "Copies the files from the local folder above over the install folder. Files it replaces are backed up first.".to_string();
            } else if patch.kind == "file-bytes" {
                self.source_label = "Edits:".to_string();
                self.source = patch.file.clone().unwrap_or_default();
                self.info = "Changes a few bytes in the file above. The original is backed up first.".to_string();
            } else {
                self.source_label = "Edits:".to_string();
                self.source = patch.dat.clone().unwrap_or_default();
                self.info = "Edits one string constant in a Java class inside the file above. The original is backed up first.".to_string();
            }
        }
        if patch.community {
            let mut tag = String::from("Community patch");
            if !patch.author.is_empty() {
                tag.push_str(&format!(" by {}", patch.author));
            }
            if !patch.community_version.is_empty() {
                tag.push_str(&format!(" (v{})", patch.community_version));
            }
            tag.push('.');
            self.info = format!("{tag}\n{}", self.info);
        }
        if let Some(n) = &patch.note {
            if !n.is_empty() {
                self.info.push('\n');
                self.info.push_str(n);
            }
        }
    }

    /// Reload the recipe list (built-in + installed community patches), keeping the choice.
    fn reload_recipes(&mut self) {
        let want_game = self.game().map(|g| g.id.clone());
        let want_patch = self.patch().map(|p| p.id.clone());
        let (installed, _) = community::installed(&self.home);
        self.community_installed = installed;
        match community::load_all(&self.home) {
            Ok(rs) => {
                self.recipes = rs;
                self.game_idx = want_game
                    .and_then(|id| self.recipes.iter().position(|g| g.id == id))
                    .unwrap_or(0);
                self.patch_idx = want_patch
                    .and_then(|id| {
                        self.recipes
                            .get(self.game_idx)
                            .and_then(|g| g.patches.iter().position(|p| p.id == id))
                    })
                    .unwrap_or(0);
                self.on_patch_changed();
            }
            Err(e) => {
                self.pending_message =
                    Some((format!("Could not reload the patch list: {e}"), true));
            }
        }
    }

    fn fetch_community(&mut self) {
        if self.community_loading {
            return;
        }
        self.community_loading = true;
        if self.show_community {
            self.community_msg = "Loading community patches...".to_string();
        }
        let _ = self.cmd_tx.send(WorkerCmd::CommunityFetch {
            url: self.community_url.clone(),
            api_key: self.community_api_key.clone(),
        });
    }

    fn publish_community(&mut self) {
        if self.community_loading {
            return;
        }
        let recipe = if self.upload_build {
            match self.build_recipe() {
                Ok(r) => r,
                Err(e) => {
                    self.community_msg = format!("Error: {e}");
                    return;
                }
            }
        } else {
            let (_, path) = match self.upload_recipes.get(self.upload_recipe) {
                Some(x) => x.clone(),
                None => {
                    self.community_msg = "Choose a recipe to share.".to_string();
                    return;
                }
            };
            match community::recipe_from_file(&path) {
                Ok(r) => r,
                Err(e) => {
                    self.community_msg = format!("Error: {e}");
                    return;
                }
            }
        };
        let key = self.upload_key.trim().to_string();
        let token = match self.community_installed.iter().find(|e| e.key == key) {
            Some(e) if !e.edit_token.is_empty() => e.edit_token.clone(),
            _ => community::new_edit_token(),
        };
        self.community_loading = true;
        self.community_msg = "Uploading...".to_string();
        let _ = self.cmd_tx.send(WorkerCmd::CommunityPublish {
            url: self.community_url.clone(),
            api_key: self.community_api_key.clone(),
            key,
            name: self.upload_name.clone(),
            author: self.upload_author.clone(),
            version: self.upload_version.clone(),
            description: self.upload_desc.clone(),
            recipe,
            token,
        });
    }

    fn install_community(&mut self, e: &community::Entry) {
        match community::install_entry(&self.home, e) {
            Ok(path) => {
                self.push_log(&format!(
                    "Community patch added: {} ({})",
                    e.name,
                    path.display()
                ));
                self.community_msg =
                    format!("Added \"{}\". Pick it in the Patch list.", e.name);
                self.reload_recipes();
            }
            Err(err) => {
                self.community_msg = format!("Error: {err}");
            }
        }
    }

    fn remove_community(&mut self, key: &str) {
        match community::remove_entry(&self.home, key) {
            Ok(true) => {
                self.push_log(&format!("Community patch removed: {key}"));
                self.community_msg = format!("Removed \"{key}\".");
                self.reload_recipes();
            }
            Ok(false) => {
                self.community_msg = format!("No community patch \"{key}\" is installed.");
            }
            Err(err) => {
                self.community_msg = format!("Error: {err}");
            }
        }
    }

    /// Pick one of the listed games in the Share builder.
    fn set_build_game(&mut self, idx: usize) {
        if let Some(g) = self.recipes.get(idx).cloned() {
            self.build_game_idx = idx;
            self.build_game_name = g.name;
            self.build_game_id = g.id;
            self.build_exe = g.exe;
        }
    }

    fn fill_builder_game_from_main(&mut self) {
        if self.game_idx < self.recipes.len() {
            self.set_build_game(self.game_idx);
        }
    }

    fn prefill_builder(&mut self) {
        if self.build_game_name.trim().is_empty() {
            self.fill_builder_game_from_main();
        }
        if self.build_dest.trim().is_empty() {
            self.build_dest = ".".to_string();
        }
    }

    /// Recipe made from the Share form fields (a new patch for the chosen game).
    fn build_recipe(&self) -> std::result::Result<Recipe, String> {
        let gname = self.build_game_name.trim().to_string();
        if gname.is_empty() {
            return Err("enter a game name".to_string());
        }
        let gid = {
            let s = slug(&self.build_game_id);
            if s.is_empty() {
                slug(&gname)
            } else {
                s
            }
        };
        if gid.is_empty() {
            return Err("enter a game id (lowercase letters, digits, - and _)".to_string());
        }
        let exe = self.build_exe.trim().to_string();
        if exe.is_empty() {
            return Err("enter the game EXE file name (for example game.exe)".to_string());
        }
        let mut pid = slug(&self.build_patch_id);
        if pid.is_empty() {
            pid = slug(&self.build_patch_name);
        }
        if pid.is_empty() {
            pid = self.build_kind.default_id().to_string();
        }
        let pname = if self.build_patch_name.trim().is_empty() {
            self.build_kind.label().to_string()
        } else {
            self.build_patch_name.trim().to_string()
        };
        let dest_raw = self.build_dest.trim();
        let dest = if dest_raw.is_empty() { "." } else { dest_raw };
        let src = clean(&self.build_source);
        let mut p = Patch {
            id: pid,
            name: pname,
            ..Default::default()
        };
        match self.build_kind {
            BuildKind::FilesFolder => {
                if src.is_empty() || !Path::new(&src).is_dir() {
                    return Err(format!(
                        "choose the folder with the patch files (not found: {})",
                        if src.is_empty() { "(empty)" } else { &src }
                    ));
                }
                p.kind = "files-overlay".to_string();
                p.from_dir = Some(src);
                p.dest = Some(dest.to_string());
            }
            BuildKind::ZipFile => {
                if src.is_empty() || !Path::new(&src).is_file() {
                    return Err(format!(
                        "choose a ZIP file (not found: {})",
                        if src.is_empty() { "(empty)" } else { &src }
                    ));
                }
                p.kind = "zip-overlay".to_string();
                p.local_zip = Some(src);
                p.dest = Some(dest.to_string());
            }
            BuildKind::ZipUrl => {
                if !(src.starts_with("https://") || src.starts_with("http://")) {
                    return Err("enter the ZIP URL (https://...)".to_string());
                }
                p.kind = "zip-overlay".to_string();
                p.url = Some(src);
                p.dest = Some(dest.to_string());
            }
            BuildKind::CopyTree => {
                if src.is_empty() {
                    return Err("enter the CD folder name (for example DATA)".to_string());
                }
                if dest.trim_matches('/').is_empty() || dest == "." {
                    return Err("enter the folder inside the install (for example Data)".to_string());
                }
                p.kind = "copy-tree".to_string();
                p.cd_dir = Some(src);
                p.dest = Some(dest.to_string());
            }
            BuildKind::ClassConst => {
                p.kind = "class-const".to_string();
                p.dat = Some(self.build_dat.trim().to_string());
                p.class = Some(self.build_class.trim().to_string());
                p.find = Some(self.build_find.to_string());
                p.replace = Some(self.build_replace.to_string());
            }
            BuildKind::FileBytes => {
                p.kind = "file-bytes".to_string();
                p.file = Some(self.build_file.trim().to_string());
                p.find = Some(self.build_find.trim().to_string());
                p.replace = Some(self.build_replace.trim().to_string());
                let n = parse_loc(&self.build_loc)?;
                if self.build_where == 0 {
                    p.rva = Some(serde_json::Value::from(n));
                } else {
                    p.offset = Some(serde_json::Value::from(n));
                }
            }
        }
        if !(p.kind == "zip-overlay" && p.local_zip.is_some()) {
            validate_patch(&format!("game \"{gid}\""), &p, false).map_err(|e| e.to_string())?;
        }
        Ok(Recipe {
            id: gid,
            name: gname,
            exe,
            default_dir: None,
            steam_dir: None,
            patches: vec![p],
        })
    }

    /// Form of the Share window for building a patch (game, type, files or URL).
    fn build_form(&mut self, ui: &mut egui::Ui, enabled: bool) {
        if flat_button(ui, "Use the game selected on the main window", enabled) {
            self.fill_builder_game_from_main();
        }
        ui.add_space(2.0);
        egui::Grid::new("build_grid")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Game").color(WEAK));
                let cur = self
                    .recipes
                    .get(self.build_game_idx)
                    .map(|g| g.name.clone())
                    .unwrap_or_else(|| "(no games found)".to_string());
                let mut pick: Option<usize> = None;
                ui.add_enabled_ui(enabled, |ui| {
                    egui::ComboBox::from_id_salt("build_game")
                        .width(360.0)
                        .selected_text(cur)
                        .show_ui(ui, |ui| {
                            for (i, r) in self.recipes.iter().enumerate() {
                                if ui
                                    .selectable_label(i == self.build_game_idx, &r.name)
                                    .clicked()
                                {
                                    pick = Some(i);
                                }
                            }
                        });
                });
                if let Some(i) = pick {
                    self.set_build_game(i);
                }
                ui.end_row();
                ui.label(egui::RichText::new("Patch type").color(WEAK));
                egui::ComboBox::from_id_salt("build_kind")
                    .width(360.0)
                    .selected_text(self.build_kind.label())
                    .show_ui(ui, |ui| {
                        for k in BuildKind::ALL {
                            ui.selectable_value(&mut self.build_kind, k, k.label());
                        }
                    });
                ui.end_row();
                ui.label(egui::RichText::new("Patch id").color(WEAK));
                ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.build_patch_id)
                        .desired_width(360.0)
                        .hint_text("short id (optional, from the patch name)"),
                );
                ui.end_row();
                ui.label(egui::RichText::new("Patch name").color(WEAK));
                ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.build_patch_name)
                        .desired_width(360.0)
                        .hint_text("shown in the patch list"),
                );
                ui.end_row();
            });
        ui.add_space(2.0);
        egui::Grid::new("build_grid2")
            .num_columns(3)
            .spacing([10.0, 6.0])
            .show(ui, |ui| match self.build_kind {
                BuildKind::FilesFolder => {
                    ui.label(egui::RichText::new("Files from folder").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_source)
                            .desired_width(280.0)
                            .hint_text("folder with the files to upload"),
                    );
                    if flat_button(ui, "Browse...", enabled) {
                        let start = browse_start(&self.build_source, &self.home);
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("Choose the folder with the patch files")
                            .set_directory(&start)
                            .pick_folder()
                        {
                            self.build_source = p.to_string_lossy().replace('\\', "/");
                        }
                    }
                    ui.end_row();
                    ui.label(egui::RichText::new("Into folder").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_dest)
                            .desired_width(360.0)
                            .hint_text("folder inside the install (default .)"),
                    );
                    ui.end_row();
                }
                BuildKind::ZipFile => {
                    ui.label(egui::RichText::new("ZIP file").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_source)
                            .desired_width(280.0)
                            .hint_text("ZIP file to upload"),
                    );
                    if flat_button(ui, "Browse...", enabled) {
                        let start = browse_start(&self.build_source, &self.home);
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("Choose the ZIP file to upload")
                            .set_directory(&start)
                            .add_filter("ZIP file", &["zip"])
                            .add_filter("All files", &["*"])
                            .pick_file()
                        {
                            self.build_source = p.to_string_lossy().replace('\\', "/");
                        }
                    }
                    ui.end_row();
                    ui.label(egui::RichText::new("Into folder").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_dest)
                            .desired_width(360.0)
                            .hint_text("folder inside the install (default .)"),
                    );
                    ui.end_row();
                }
                BuildKind::ZipUrl => {
                    ui.label(egui::RichText::new("ZIP URL").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_source)
                            .desired_width(360.0)
                            .hint_text("https://..."),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("Into folder").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_dest)
                            .desired_width(360.0)
                            .hint_text("folder inside the install (default .)"),
                    );
                    ui.end_row();
                }
                BuildKind::CopyTree => {
                    ui.label(egui::RichText::new("CD folder").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_source)
                            .desired_width(360.0)
                            .hint_text("folder on the CD / ISO, for example DATA"),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("Into folder").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_dest)
                            .desired_width(360.0)
                            .hint_text("folder inside the install, for example Data"),
                    );
                    ui.end_row();
                }
                BuildKind::ClassConst => {
                    ui.label(egui::RichText::new("DAT file").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_dat)
                            .desired_width(360.0)
                            .hint_text("ZIP / DAT file inside the install, for example code/app.dat"),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("Class").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_class)
                            .desired_width(360.0)
                            .hint_text("entry name of the .class file"),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("Find").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_find)
                            .desired_width(360.0)
                            .hint_text("string in the class (must occur once)"),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("Replace").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_replace)
                            .desired_width(360.0)
                            .hint_text("new string ({install} becomes the install folder)"),
                    );
                    ui.end_row();
                }
                BuildKind::FileBytes => {
                    ui.label(egui::RichText::new("File").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_file)
                            .desired_width(360.0)
                            .hint_text("file inside the install, for example game.exe"),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("At").color(WEAK));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("build_where")
                            .width(90.0)
                            .selected_text(if self.build_where == 0 { "RVA" } else { "offset" })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.build_where, 0, "RVA");
                                ui.selectable_value(&mut self.build_where, 1, "offset");
                            });
                        ui.add_enabled(
                            enabled,
                            egui::TextEdit::singleline(&mut self.build_loc)
                                .desired_width(250.0)
                                .hint_text("0x7475 or 1900"),
                        );
                    });
                    ui.end_row();
                    ui.label(egui::RichText::new("Find (hex)").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_find)
                            .desired_width(360.0)
                            .hint_text("bytes found in the file, for example 76 20"),
                    );
                    ui.end_row();
                    ui.label(egui::RichText::new("Replace (hex)").color(WEAK));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.build_replace)
                            .desired_width(360.0)
                            .hint_text("same length, for example 72 20"),
                    );
                    ui.end_row();
                }
            });
        let hint = match self.build_kind {
            BuildKind::FilesFolder => "The folder is zipped and uploaded to the community store when you click Publish. The shared patch becomes a download from the store link.",
            BuildKind::ZipFile => "The ZIP file is uploaded to the community store when you click Publish. The shared patch becomes a download from the store link.",
            BuildKind::ZipUrl => "Use an https:// ZIP link. The game is checked against the EXE name of the chosen game when the patch is applied.",
            _ => "The patch only changes files inside the game install folder, and Undo can revert it.",
        };
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(egui::RichText::new(hint).size(11.0).color(WEAK)).wrap(),
        );
    }

    fn browse_dir(&mut self) {
        let cur = clean(&self.install);
        let mut start = cur.clone();
        if !Path::new(&start).is_dir() {
            let def = self.game().map(steam::default_install).unwrap_or_default();
            start = if !def.is_empty() && Path::new(&def).is_dir() {
                def
            } else {
                self.home.to_string_lossy().into_owned()
            };
        }
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Choose the game install folder")
            .set_directory(&start)
            .pick_folder()
        {
            self.install = path.to_string_lossy().replace('\\', "/");
        }
    }

    fn browse_source(&mut self) {
        let start = browse_start(&self.source, &self.home);
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Choose the CD image (ISO)")
            .set_directory(&start)
            .add_filter("CD image", &["iso"])
            .add_filter("All files", &["*"])
            .pick_file()
        {
            self.source = path.to_string_lossy().replace('\\', "/");
        }
    }

    fn on_apply(&mut self) {
        if self.busy {
            return;
        }
        let game = match self.current_game() {
            Some(g) => g,
            None => {
                self.pending_message = Some(("Choose a game first.".to_string(), true));
                return;
            }
        };
        let patch = match self.patch() {
            Some(p) => p,
            None => {
                self.pending_message = Some(("Choose a patch first.".to_string(), true));
                return;
            }
        };
        let install = clean(&self.install);
        if install.is_empty() || !Path::new(&install).is_dir() {
            self.pending_message = Some((
                format!(
                    "Install folder not found:\n{}",
                    if install.is_empty() { "(empty)" } else { &install }
                ),
                true,
            ));
            return;
        }
        let mut source = None;
        if patch_needs_source(&patch) {
            let s = clean(&self.source);
            if s.is_empty() {
                self.pending_message = Some((
                    "Enter the ISO file or CD drive (for example D:), or click Browse.".to_string(),
                    true,
                ));
                return;
            }
            source = Some(s);
        }
        self.busy = true;
        let _ = self.cmd_tx.send(WorkerCmd::Apply {
            game,
            patch,
            install: abspath(Path::new(&install)).to_string_lossy().into_owned(),
            source,
        });
    }

    fn on_undo(&mut self) {
        if self.busy {
            return;
        }
        let game = match self.current_game() {
            Some(g) => g,
            None => {
                self.pending_message = Some(("Choose a game first.".to_string(), true));
                return;
            }
        };
        let install = clean(&self.install);
        if install.is_empty() || !Path::new(&install).is_dir() {
            self.pending_message = Some((
                format!(
                    "Install folder not found:\n{}",
                    if install.is_empty() { "(empty)" } else { &install }
                ),
                true,
            ));
            return;
        }
        self.busy = true;
        let _ = self.cmd_tx.send(WorkerCmd::Undo {
            game,
            install: abspath(Path::new(&install)).to_string_lossy().into_owned(),
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && self.busy {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.push_log("Please wait for the current patch to finish.");
        }
        loop {
            match self.ev_rx.try_recv() {
                Ok(UiEvent::Log(s)) => self.push_log(&s),
                Ok(UiEvent::Ask { text, reply }) => {
                    self.pending_confirm = Some((text, reply));
                }
                Ok(UiEvent::Info(s)) => self.pending_message = Some((s, false)),
                Ok(UiEvent::Error(s)) => self.pending_message = Some((s, true)),
                Ok(UiEvent::Community(res)) => {
                    self.community_loading = false;
                    match res {
                        Ok(sync) => {
                            self.community_entries = Some(sync.entries);
                            if !sync.updated.is_empty() {
                                self.reload_recipes();
                                self.community_msg = format!(
                                    "Updated {} installed community patch(es).",
                                    sync.updated.len()
                                );
                            } else if self.show_community {
                                self.community_msg = "List updated.".to_string();
                            }
                        }
                        Err(e) => {
                            self.community_entries = None;
                            self.community_msg = e;
                        }
                    }
                }
                Ok(UiEvent::CommunityPublished(res)) => {
                    self.community_loading = false;
                    match res {
                        Ok(status) => {
                            let what = if status == "updated" { "Updated" } else { "Published" };
                            let key = self.upload_key.trim().to_string();
                            self.community_msg =
                                format!("{what} \"{key}\" on the community store.");
                            self.push_log(&format!("Community patch {what}: {key}"));
                            self.show_upload = false;
                            self.reload_recipes();
                            self.fetch_community();
                        }
                        Err(e) => self.community_msg = format!("Error: {e}"),
                    }
                }
                Ok(UiEvent::Done) => self.busy = false,
                Err(_) => break,
            }
        }

        if self.icon.is_none() {
            if let Some(data) = load_icon() {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [data.width as usize, data.height as usize],
                    &data.rgba,
                );
                self.icon =
                    Some(ctx.load_texture("jackpatch-icon", image, egui::TextureOptions::LINEAR));
            }
        }

        let modal_open = self.pending_confirm.is_some() || self.pending_message.is_some();
        let dialog_can_press = !self.busy && !modal_open;
        let can_press = dialog_can_press && !self.show_community;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::same(18.0)),
            )
            .show(ctx, |ui| {
                // header
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.icon {
                        ui.add(
                            egui::Image::from_texture(egui::load::SizedTexture::new(
                                tex.id(),
                                egui::vec2(54.0, 54.0),
                            ))
                            .rounding(egui::Rounding::same(12.0)),
                        );
                        ui.add_space(6.0);
                    }
                    ui.vertical(|ui| {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new("JackPatch")
                                .size(26.0)
                                .strong()
                                .color(TEXT),
                        );
                        ui.label(
                            egui::RichText::new("No-CD / hard-drive patches for disc-era games")
                                .size(13.0)
                                .color(WEAK),
                        );
                    });
                });

                ui.add_space(14.0);

                // form
                egui::Frame::none()
                    .fill(PANEL)
                    .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER))
                    .rounding(egui::Rounding::same(10.0))
                    .inner_margin(egui::Margin::same(16.0))
                    .show(ui, |ui| {
                        let browse_w = 86.0;
                        let gap = 8.0;
                        let field_w =
                            (ui.available_width() - 110.0 - browse_w - gap * 2.0).max(180.0);
                        egui::Grid::new("form")
                            .num_columns(3)
                            .spacing([gap, 10.0])
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new("Game").color(WEAK));
                                let cur = self.game_name();
                                let mut changed = false;
                                egui::ComboBox::from_id_salt("game")
                                    .width(field_w)
                                    .selected_text(cur)
                                    .show_ui(ui, |ui| {
                                        for (i, r) in self.recipes.iter().enumerate() {
                                            if ui
                                                .selectable_value(&mut self.game_idx, i, &r.name)
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                                if changed {
                                    self.on_game_changed();
                                }
                                ui.end_row();

                                ui.label(egui::RichText::new("Patch").color(WEAK));
                                let cur = self.patch_name();
                                let cur = if cur.is_empty() {
                                    "(no patches yet)".to_string()
                                } else {
                                    cur
                                };
                                let mut changed = false;
                                egui::ComboBox::from_id_salt("patch")
                                    .width(field_w)
                                    .selected_text(cur)
                                    .show_ui(ui, |ui| {
                                        if let Some(g) = self.recipes.get(self.game_idx) {
                                            for (i, p) in g.patches.iter().enumerate() {
                                                let label = if p.community {
                                                    format!("{} [community]", p.name)
                                                } else {
                                                    p.name.clone()
                                                };
                                                if ui
                                                    .selectable_value(
                                                        &mut self.patch_idx,
                                                        i,
                                                        label,
                                                    )
                                                    .changed()
                                                {
                                                    changed = true;
                                                }
                                            }
                                        }
                                    });
                                if changed {
                                    self.on_patch_changed();
                                }
                                ui.end_row();

                                ui.label(egui::RichText::new("Install folder").color(WEAK));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.install)
                                        .desired_width(field_w),
                                );
                                if flat_button(ui, "Browse...", can_press) {
                                    self.browse_dir();
                                }
                                ui.end_row();

                                let label = self.source_label.trim_end_matches(':').to_string();
                                ui.label(egui::RichText::new(label).color(WEAK));
                                ui.add_enabled(
                                    self.source_editable,
                                    egui::TextEdit::singleline(&mut self.source)
                                        .desired_width(field_w),
                                );
                                if flat_button(ui, "Browse...", self.source_browsable && can_press) {
                                    self.browse_source();
                                }
                                ui.end_row();
                            });

                        ui.add_space(12.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(self.info.clone())
                                    .size(13.0)
                                    .color(WEAK),
                            )
                            .wrap(),
                        );
                    });

                ui.add_space(12.0);

                // actions
                ui.horizontal(|ui| {
                    if primary_button(ui, "Apply patch", can_press) {
                        self.on_apply();
                    }
                    if secondary_button(ui, "Undo patch", can_press) {
                        self.on_undo();
                    }
                    if secondary_button(ui, "Community...", can_press) {
                        self.show_community = true;
                        self.fetch_community();
                    }
                    if self.busy {
                        ui.add_space(6.0);
                        ui.spinner();
                        ui.label(egui::RichText::new("Working...").color(WEAK));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let quit = egui::Button::new(egui::RichText::new("Quit").color(TEXT))
                            .fill(egui::Color32::TRANSPARENT)
                            .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER))
                            .rounding(egui::Rounding::same(7.0))
                            .min_size(egui::vec2(80.0, 36.0));
                        if ui.add(quit).clicked() {
                            if self.busy {
                                self.push_log("Please wait for the current patch to finish.");
                            } else {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                    });
                });

                ui.add_space(14.0);
                ui.label(
                    egui::RichText::new("OUTPUT")
                        .size(11.0)
                        .strong()
                        .color(WEAK),
                );
                ui.add_space(2.0);
                let out_h = (ui.available_height() - 4.0).max(110.0);
                egui::Frame::none()
                    .fill(LOG_BG)
                    .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER))
                    .rounding(egui::Rounding::same(8.0))
                    .inner_margin(egui::Margin::same(10.0))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height((out_h - 20.0).max(80.0))
                            .stick_to_bottom(true)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.log)
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(10)
                                        .font(egui::TextStyle::Monospace)
                                        .text_color(TEXT)
                                        .frame(false)
                                        .interactive(false),
                                );
                            });
                    });
            });

        // confirmation dialog (answer goes back to the worker)
        let mut answer: Option<bool> = None;
        if let Some((text, _)) = &self.pending_confirm {
            egui::Window::new(egui::RichText::new("Confirm").strong().color(TEXT))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_max_width(460.0);
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(text.as_str()).color(TEXT));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary_button(ui, "Yes, continue", true) {
                            answer = Some(true);
                        }
                        if secondary_button(ui, "No, cancel", true) {
                            answer = Some(false);
                        }
                    });
                });
        }
        if let Some(a) = answer {
            if let Some((_, reply)) = self.pending_confirm.take() {
                let _ = reply.send(a);
            }
        }

        // information or error message
        let mut close_msg = false;
        if let Some((text, is_error)) = &self.pending_message {
            let title = if *is_error {
                egui::RichText::new("Error").strong().color(DANGER)
            } else {
                egui::RichText::new("JackPatch").strong().color(TEXT)
            };
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_max_width(460.0);
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(text.as_str()).color(TEXT));
                    ui.add_space(10.0);
                    if primary_button(ui, "OK", true) {
                        close_msg = true;
                    }
                });
        }
        if close_msg {
            self.pending_message = None;
        }

        // community patches window
        if self.show_community {
            let entries = self.community_entries.clone();
            let installed = self.community_installed.clone();
            let loading = self.community_loading;
            let mut do_refresh = false;
            let mut do_close = false;
            let mut do_publish = false;
            let mut get_entry: Option<community::Entry> = None;
            let mut remove_key: Option<String> = None;
            let recipe_names: Vec<String> = self
                .upload_recipes
                .iter()
                .map(|(n, _)| n.clone())
                .collect();
            let mut upload_recipe = self.upload_recipe.min(recipe_names.len().saturating_sub(1));
            let mut upload_key = self.upload_key.clone();
            let mut upload_name = self.upload_name.clone();
            let mut upload_author = self.upload_author.clone();
            let mut upload_version = self.upload_version.clone();
            let mut upload_desc = self.upload_desc.clone();
            let mut show_upload = self.show_upload;
            egui::Window::new(egui::RichText::new("Community patches").strong().color(TEXT))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_width(580.0);
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(0x35, 0x28, 0x10))
                        .stroke(egui::Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.55)))
                        .rounding(egui::Rounding::same(8.0))
                        .inner_margin(egui::Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "Community patches are not made by the JackPatch author. Anyone can upload them, so the quality and safety of patches can vary. Only add patches you trust: a patch can download files and change files in the install folder.",
                                    )
                                    .size(12.0)
                                    .color(ACCENT),
                                )
                                .wrap(),
                            );
                        });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if flat_button(ui, "Refresh", dialog_can_press && !loading) {
                            do_refresh = true;
                        }
                        if flat_button(ui, "Share a patch...", dialog_can_press) {
                            show_upload = !show_upload;
                        }
                        if !self.community_msg.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(self.community_msg.clone())
                                        .size(12.0)
                                        .color(WEAK),
                                )
                                .wrap(),
                            );
                        }
                    });
                    ui.add_space(4.0);
                    match &entries {
                        None => {
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new("Click Refresh to load the list.").color(WEAK),
                            );
                        }
                        Some(list) if list.is_empty() => {
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(
                                    "No community patches are listed at this URL yet.",
                                )
                                .color(WEAK),
                            );
                        }
                        Some(list) => {
                            egui::ScrollArea::vertical()
                                .max_height(320.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for e in list {
                                        let inst = installed.iter().find(|x| x.key == e.key);
                                        egui::Frame::none()
                                            .fill(LOG_BG)
                                            .stroke(egui::Stroke::new(1.0_f32, PANEL_BORDER))
                                            .rounding(egui::Rounding::same(8.0))
                                            .inner_margin(egui::Margin::same(10.0))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    ui.vertical(|ui| {
                                                        ui.label(
                                                            egui::RichText::new(&e.name)
                                                                .strong()
                                                                .color(TEXT),
                                                        );
                                                        let mut sub =
                                                            format!("game: {}", e.recipe.name);
                                                        if !e.author.is_empty() {
                                                            sub.push_str(&format!(
                                                                "  by {}",
                                                                e.author
                                                            ));
                                                        }
                                                        if !e.version.is_empty() {
                                                            sub.push_str(&format!(
                                                                "  v{}",
                                                                e.version
                                                            ));
                                                        }
                                                        ui.label(
                                                            egui::RichText::new(sub)
                                                                .size(11.0)
                                                                .color(WEAK),
                                                        );
                                                    });
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            if inst.is_some()
                                                                && flat_button(
                                                                    ui,
                                                                    "Remove",
                                                                    dialog_can_press,
                                                                )
                                                            {
                                                                remove_key =
                                                                    Some(e.key.clone());
                                                            }
                                                            match inst {
                                                                None => {
                                                                    if flat_button(
                                                                        ui,
                                                                        "Get",
                                                                        dialog_can_press,
                                                                    ) {
                                                                        get_entry =
                                                                            Some(e.clone());
                                                                    }
                                                                }
                                                                Some(x)
                                                                    if x.version
                                                                        != e.version =>
                                                                {
                                                                    if flat_button(
                                                                        ui,
                                                                        "Update",
                                                                        dialog_can_press,
                                                                    ) {
                                                                        get_entry =
                                                                            Some(e.clone());
                                                                    }
                                                                }
                                                                Some(_) => {
                                                                    ui.label(
                                                                        egui::RichText::new(
                                                                            "Installed",
                                                                        )
                                                                        .size(12.0)
                                                                        .color(WEAK),
                                                                    );
                                                                }
                                                            }
                                                        },
                                                    );
                                                });
                                                if !e.description.is_empty() {
                                                    ui.add_space(2.0);
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(&e.description)
                                                                .size(12.0)
                                                                .color(WEAK),
                                                        )
                                                        .wrap(),
                                                    );
                                                }
                                                for p in &e.recipe.patches {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(format!(
                                                                "patch: {} - {}",
                                                                p.id, p.name
                                                            ))
                                                            .size(11.0)
                                                            .color(WEAK),
                                                        )
                                                        .wrap(),
                                                    );
                                                }
                                            });
                                        ui.add_space(6.0);
                                    }
                                });
                        }
                    }
                    if show_upload {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new("Share a patch").strong().color(TEXT));
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "The patch is put on the community store at once and checked by the server before it is stored. Local-only fields (default_dir, steam_dir, default_source) are removed. Folders used by files-overlay patches, and ZIP files you pick here, are uploaded to the store first; the shared patch then downloads its files from the store link. To publish an update, use the same Key and a new Version.",
                                )
                                .size(11.0)
                                .color(WEAK),
                            )
                            .wrap(),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Patch source").color(WEAK));
                            if ui
                                .selectable_label(self.upload_build, "Build a patch here")
                                .clicked()
                            {
                                if !self.upload_build {
                                    self.upload_build = true;
                                    self.prefill_builder();
                                }
                            }
                            if ui
                                .selectable_label(!self.upload_build, "Recipe file")
                                .clicked()
                            {
                                self.upload_build = false;
                            }
                        });
                        if self.upload_build {
                            self.prefill_builder();
                            self.build_form(ui, dialog_can_press && !loading);
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("Recipe").color(WEAK));
                                let cur = recipe_names
                                    .get(upload_recipe)
                                    .cloned()
                                    .unwrap_or_else(|| "(no recipes found)".to_string());
                                egui::ComboBox::from_id_salt("upload_recipe")
                                    .selected_text(cur)
                                    .show_ui(ui, |ui| {
                                        for (i, n) in recipe_names.iter().enumerate() {
                                            ui.selectable_value(&mut upload_recipe, i, n);
                                        }
                                    });
                            });
                        }
                        egui::Grid::new("upload_grid")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new("Key (a-z, 0-9, -, _)").color(WEAK));
                                ui.add(
                                    egui::TextEdit::singleline(&mut upload_key)
                                        .desired_width(360.0)
                                        .hint_text("my-cool-fix"),
                                );
                                ui.end_row();
                                ui.label(egui::RichText::new("Name").color(WEAK));
                                ui.add(
                                    egui::TextEdit::singleline(&mut upload_name)
                                        .desired_width(360.0)
                                        .hint_text("shown in the list (optional, uses the patch name)"),
                                );
                                ui.end_row();
                                ui.label(egui::RichText::new("Author").color(WEAK));
                                ui.add(
                                    egui::TextEdit::singleline(&mut upload_author)
                                        .desired_width(360.0)
                                        .hint_text("your name (optional)"),
                                );
                                ui.end_row();
                                ui.label(egui::RichText::new("Version").color(WEAK));
                                ui.add(
                                    egui::TextEdit::singleline(&mut upload_version)
                                        .desired_width(360.0)
                                        .hint_text("for example 1.0"),
                                );
                                ui.end_row();
                                ui.label(egui::RichText::new("Description").color(WEAK));
                                ui.add(
                                    egui::TextEdit::singleline(&mut upload_desc)
                                        .desired_width(360.0)
                                        .hint_text("what the patch does (optional)"),
                                );
                                ui.end_row();
                            });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if flat_button(
                                ui,
                                "Publish",
                                dialog_can_press && !loading && !upload_key.trim().is_empty(),
                            ) {
                                do_publish = true;
                            }
                            ui.label(
                                egui::RichText::new("Keep the key: only you can update this patch.")
                                    .size(11.0)
                                    .color(WEAK),
                            );
                        });
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if secondary_button(ui, "Close", true) {
                            do_close = true;
                        }
                    });
                });
            self.show_upload = show_upload;
            self.upload_recipe = upload_recipe;
            self.upload_key = upload_key;
            self.upload_name = upload_name;
            self.upload_author = upload_author;
            self.upload_version = upload_version;
            self.upload_desc = upload_desc;
            if do_refresh {
                self.fetch_community();
            }
            if do_publish {
                self.publish_community();
            }
            if let Some(e) = get_entry {
                self.install_community(&e);
            }
            if let Some(k) = remove_key {
                self.remove_community(&k);
            }
            if do_close {
                self.show_community = false;
            }
        }

        if self.busy || modal_open || self.community_loading {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> App {
        let (tx, _rx) = mpsc::channel::<WorkerCmd>();
        let (_etx, erx) = mpsc::channel::<UiEvent>();
        App::new(Vec::new(), std::env::temp_dir(), tx, erx)
    }

    fn test_recipe(id: &str, name: &str, exe: &str) -> Recipe {
        Recipe {
            id: id.to_string(),
            name: name.to_string(),
            exe: exe.to_string(),
            default_dir: None,
            steam_dir: None,
            patches: Vec::new(),
        }
    }

    #[test]
    fn builds_patch_from_form_fields() {
        let mut app = test_app();
        app.upload_build = true;
        app.recipes.push(test_recipe(
            "ydkj5",
            "You Don't Know Jack 5th Dementia",
            "YDKJ5.exe",
        ));
        app.set_build_game(0);
        assert_eq!(app.build_game_name, "You Don't Know Jack 5th Dementia");
        assert_eq!(app.build_game_id, "ydkj5");
        assert_eq!(app.build_exe, "YDKJ5.exe");
        app.build_patch_name = "No CD fix".into();
        app.build_kind = BuildKind::FilesFolder;
        let dir = std::env::temp_dir().join("jackpatch-gui-test-files");
        std::fs::create_dir_all(&dir).unwrap();
        app.build_source = dir.to_string_lossy().into_owned();
        let r = app.build_recipe().unwrap();
        assert_eq!(r.id, "ydkj5");
        assert_eq!(r.exe, "YDKJ5.exe");
        assert_eq!(r.patches[0].id, "no-cd-fix");
        assert_eq!(r.patches[0].kind, "files-overlay");
        assert_eq!(r.patches[0].from_dir.as_deref(), Some(app.build_source.as_str()));
        assert_eq!(r.patches[0].dest.as_deref(), Some("."));
        let _ = std::fs::remove_dir_all(&dir);

        app.build_kind = BuildKind::ZipFile;
        app.build_source = "C:/nope/missing.zip".into();
        assert!(app.build_recipe().is_err());
        let zip = std::env::temp_dir().join("jackpatch-gui-test.zip");
        std::fs::write(&zip, b"PK").unwrap();
        app.build_source = zip.to_string_lossy().into_owned();
        app.build_dest = "data".into();
        let r = app.build_recipe().unwrap();
        assert_eq!(r.patches[0].kind, "zip-overlay");
        assert_eq!(r.patches[0].local_zip.as_deref(), Some(app.build_source.as_str()));
        assert_eq!(r.patches[0].dest.as_deref(), Some("data"));
        let _ = std::fs::remove_file(&zip);

        app.build_kind = BuildKind::ZipUrl;
        app.build_source = "http://example.com/a.zip".into();
        let r = app.build_recipe().unwrap();
        assert_eq!(r.patches[0].url.as_deref(), Some("http://example.com/a.zip"));
        assert!(r.patches[0].local_zip.is_none());
        app.build_source = "not a url".into();
        assert!(app.build_recipe().is_err());

        app.build_kind = BuildKind::FileBytes;
        app.build_source.clear();
        app.build_file = "game.exe".into();
        app.build_find = "76 20".into();
        app.build_replace = "72 20".into();
        app.build_loc = "0x7475".into();
        let r = app.build_recipe().unwrap();
        assert_eq!(r.patches[0].rva, Some(serde_json::Value::from(0x7475u64)));
        app.build_where = 1;
        app.build_loc = "512".into();
        let r = app.build_recipe().unwrap();
        assert_eq!(r.patches[0].offset, Some(serde_json::Value::from(512u64)));
        assert!(r.patches[0].rva.is_none());
    }

    #[test]
    fn build_patch_is_default_and_uses_game_list() {
        let mut app = test_app();
        assert!(app.upload_build);
        app.recipes.push(test_recipe(
            "ydkj5",
            "You Don't Know Jack 5th Dementia",
            "YDKJ5.exe",
        ));
        app.recipes.push(test_recipe(
            "ydkj6",
            "You Don't Know Jack Volume 6: The Lost Gold",
            "YDKJ6.exe",
        ));
        app.fill_builder_game_from_main();
        assert_eq!(app.build_game_id, "ydkj5");
        app.set_build_game(1);
        assert_eq!(app.build_game_id, "ydkj6");
        assert_eq!(app.build_exe, "YDKJ6.exe");
    }

    #[test]
    fn recipe_with_no_patches_is_loaded_and_listed() {
        let dir = std::env::temp_dir().join("jackpatch-gui-test-nopatches");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("empty.json"),
            r#"{"id":"empty","name":"Empty Game","exe":"Empty.exe","patches":[]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("nokey.json"),
            r#"{"id":"nokey","name":"No Key Game","exe":"NoKey.exe"}"#,
        )
        .unwrap();
        let rs = crate::recipe::load_recipes(&dir).unwrap();
        assert_eq!(rs.len(), 2);
        assert!(rs.iter().all(|g| g.patches.is_empty()));
        assert!(crate::recipe::find_patch(&rs[0], None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_with_no_patches_shows_empty_state() {
        let mut app = test_app();
        app.recipes.push(test_recipe("empty", "Empty Game", "Empty.exe"));
        app.game_idx = 0;
        app.on_game_changed();
        assert!(app.patch().is_none());
        assert!(app.info.contains("no patches yet"));
        assert!(app.source.is_empty());
        // The Share builder can still build a patch for this game.
        app.set_build_game(0);
        assert_eq!(app.build_game_id, "empty");
    }
}
