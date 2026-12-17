// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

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

/// Every place an installed ghvisualize may keep its configuration: this
/// process's own, the Flatpak's and the snap's (the packaged apps keep their
/// configuration in their own directories). For tools outside the app.
pub fn known_config_paths() -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = config_path().into_iter().collect();
    // Seen from inside a sandbox, HOME may not be the real home.
    let home = std::env::var_os("SNAP_REAL_HOME")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    if let Some(home) = home {
        paths.push(home.join(".var/app/org.radiotube.ghvisualize/config/ghvisualize/config.json"));
        paths.push(home.join("snap/ghvisualize/current/.config/ghvisualize/config.json"));
    }
    let mut seen = std::collections::HashSet::new();
    paths.retain(|p| seen.insert(p.clone()));
    paths
}

/// The repositories of every ghvisualize configuration found, each once
/// (by clone path), with the configuration file it came from.
pub fn known_repos() -> Vec<(RepoEntry, PathBuf)> {
    let mut out: Vec<(RepoEntry, PathBuf)> = Vec::new();
    for path in known_config_paths() {
        let Some(c) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Config>(&s).ok())
        else {
            continue;
        };
        for r in c.repos.into_iter().filter(|r| !r.path.is_empty()) {
            if !out.iter().any(|(o, _)| o.path == r.path) {
                out.push((r, path.clone()));
            }
        }
    }
    out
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
