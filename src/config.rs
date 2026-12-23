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
    /// How high the task list in the main window may grow before it scrolls,
    /// in points, as the user last dragged it; `None` for the default (a
    /// share of the window's height).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_list_height: Option<f32>,
    /// Show Claude Code's plan usage (from `ghvisualize-agent statusline`)
    /// in the menu bar.
    #[serde(default = "yes")]
    pub show_claude_limits: bool,
}

fn default_interval() -> u32 {
    15
}

fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            refresh_minutes: default_interval(),
            git_fetch: false,
            task_list_height: None,
            show_claude_limits: true,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_list_height_is_optional() {
        // Configurations written before the setting existed still load.
        let c: Config = serde_json::from_str(r#"{"repos":[],"refresh_minutes":5}"#).unwrap();
        assert_eq!(c.task_list_height, None);
        // The default is not written out, a chosen height is.
        let json = serde_json::to_string(&Config::default()).unwrap();
        assert!(!json.contains("task_list_height"));
        let c = Config {
            task_list_height: Some(300.0),
            ..Config::default()
        };
        let back: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.task_list_height, Some(300.0));
    }

    #[test]
    fn claude_limits_show_unless_turned_off() {
        let c: Config = serde_json::from_str(r#"{"repos":[]}"#).unwrap();
        assert!(c.show_claude_limits);
        let c = Config {
            show_claude_limits: false,
            ..Config::default()
        };
        let back: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert!(!back.show_claude_limits);
    }
}
