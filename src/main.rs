// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

// No console window for release builds on Windows (debug builds keep it for logs).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod about;
mod agents_ui;
mod app;
mod conversation_ui;
mod copy_ui;
mod diff_window;
mod limits_ui;
mod merge_dialog;
mod pairing_ui;
mod pr_dialog;
mod question_ui;
mod repo_browser;
mod tasks;

// The shared modules live in the library, so `crate::model` and friends keep
// working in the app's own modules.
use ghvisualize::{
    agent, backend, claude_limits, config, conversation, diff, dropbox, instance_key, merge, model,
    pairing, phone_sync, presence, question, repo_status, review, sealed, stack,
};

/// Desktop file id of the running package: `<id>.desktop` in Flatpak,
/// `<snap>_<app>.desktop` in a snap, `ghvisualize.desktop` otherwise.
fn app_id() -> String {
    if let Ok(id) = std::env::var("FLATPAK_ID") {
        id
    } else if let Ok(snap) = std::env::var("SNAP_INSTANCE_NAME") {
        format!("{snap}_ghvisualize")
    } else {
        "ghvisualize".into()
    }
}

fn main() -> eframe::Result {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("ghvisualize")
        // Must match the desktop file name so Wayland compositors find the icon.
        .with_app_id(app_id())
        .with_inner_size([1350.0, 600.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "ghvisualize",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
