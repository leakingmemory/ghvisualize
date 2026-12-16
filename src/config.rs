use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::RepoEntry;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub repos: Vec<RepoEntry>,
    /// Auto-refresh interval in minutes; 0 disables auto refresh.
    #[serde(default = "default_interval")]
    pub refresh_minutes: u32,
    /// Run `git fetch` in local clones on refresh.
    #[serde(default)]
    pub git_fetch: bool,
}

fn default_interval() -> u32 {
    15
}

impl Default for Config {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            refresh_minutes: default_interval(),
            git_fetch: false,
        }
    }
}

pub fn config_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ghvisualize")
        .map(|d| d.config_dir().join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        config_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Config>(&s).ok())
            .map(|mut c| {
                c.repos.retain(|r| !r.path.is_empty());
                c
            })
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = config_path().ok_or_else(|| anyhow::anyhow!("no config directory"))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
