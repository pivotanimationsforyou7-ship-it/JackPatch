//! The manifest in <install>/.jackpatch/manifest.json and the backup folder beside it.
//!
//! The JSON format is the same as the Python JackPatch manifest, so either tool can undo
//! the other tool's patches.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::err::{PatchError, Result};
use crate::recipe::{abspath, rel_join};

pub const STATE_DIR: &str = ".jackpatch";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Manifest {
    #[serde(default)]
    pub games: BTreeMap<String, GameRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GameRecord {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub patches: BTreeMap<String, PatchRecord>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PatchRecord {
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<String>,
    #[serde(default)]
    pub dest: String,
    #[serde(default)]
    pub overwritten: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub struct State {
    pub root: PathBuf,
}

impl State {
    pub fn new(install: &Path) -> State {
        let install = abspath(install);
        let root = install.join(STATE_DIR);
        State { root }
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root.join("manifest.json")
    }

    pub fn load(&self) -> Result<Manifest> {
        let path = self.manifest_path();
        if !path.is_file() {
            return Ok(Manifest::default());
        }
        let text = fs::read_to_string(&path)?;
        serde_json::from_str(&text)
            .map_err(|e| PatchError(format!("manifest is damaged: {} ({e})", path.display())))
    }

    pub fn save(&self, manifest: &Manifest) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let path = self.manifest_path();
        let tmp = self.root.join("manifest.json.tmp");
        let text = serde_json::to_string_pretty(manifest)
            .map_err(|e| PatchError(format!("cannot write manifest: {e}")))?;
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn backup_root(&self, game_id: &str, patch_id: &str) -> PathBuf {
        self.root.join("backup").join(game_id).join(patch_id)
    }

    pub fn backup_path(&self, game_id: &str, patch_id: &str, rel: &str) -> PathBuf {
        rel_join(&self.backup_root(game_id, patch_id), rel)
    }
}
