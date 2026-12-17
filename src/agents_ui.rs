// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The agents serving the inbox: "N active agents" in the menu bar, and a
//! window with what each one is doing.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, RichText};

use crate::conversation::{ConvStatus, Conversation};
use crate::presence::{self, Presence};

const GREEN: Color32 = Color32::from_rgb(60, 170, 80);
const BLUE: Color32 = Color32::from_rgb(90, 140, 220);
const SCAN_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct AgentsView {
    list: Vec<Presence>,
    scanned: Option<Instant>,
    pub open: bool,
    show_inactive: bool,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl AgentsView {
    pub fn scan_if_due(&mut self) {
        if self.scanned.is_none_or(|t| t.elapsed() >= SCAN_EVERY) {
            self.scanned = Some(Instant::now());
            self.list = presence::list();
        }
    }

    fn active(&self, now: i64) -> Vec<&Presence> {
        self.list.iter().filter(|p| p.is_active(now)).collect()
    }

    /// "N active agents" for the menu bar; click to open the window.
    pub fn indicator(&mut self, ui: &mut egui::Ui) {
        let now = now();
        let active = self.active(now);
        let text = match active.len() {
            0 => RichText::new("no active agents").weak(),
            1 => RichText::new("● 1 active agent").color(GREEN),
            n => RichText::new(format!("● {n} active agents")).color(GREEN),
        };
        let mut tip = String::from(
            "Agents that polled the inbox (ghvisualize-agent inbox --from NAME) in the last \
             20 minutes. Click for details.",
        );
        for p in &active {
            let state = if p.is_waiting(now) {
                "waiting in the inbox"
            } else {
                "active"
            };
            tip.push_str(&format!("\n{}: {state}", p.name));
        }
        if ui.link(text).on_hover_text(tip).clicked() {
            self.open = !self.open;
        }
    }

    pub fn window(&mut self, ctx: &egui::Context, conversations: &[(PathBuf, Conversation)]) {
        if !self.open {
            return;
        }
        let now = now();
        let mut open = self.open;
        egui::Window::new("Agents")
            .id(egui::Id::unique("agents-window"))
            .open(&mut open)
            .default_size([620.0, 360.0])
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.weak("Agents serving the inbox. Active: polled in the last 20 minutes.");
                    ui.checkbox(&mut self.show_inactive, "show inactive");
                });
                ui.separator();
                let shown: Vec<&Presence> = self
                    .list
                    .iter()
                    .filter(|p| self.show_inactive || p.is_active(now))
                    .collect();
                if shown.is_empty() {
                    ui.weak(
                        "No agent has polled recently. An agent shows up here after \
                         `ghvisualize-agent inbox --from NAME`.",
                    );
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for p in shown {
                        let (state, color) = if p.is_waiting(now) {
                            ("waiting in the inbox", GREEN)
                        } else if p.is_active(now) {
                            ("active", GREEN)
                        } else {
                            ("inactive", ui.visuals().weak_text_color())
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&p.name).strong());
                            ui.colored_label(color, state);
                            ui.weak(format!(
                                "last poll {}",
                                crate::pr_dialog::since(&p.last_poll, now)
                            ));
                        });
                        ui.indent(("agent", &p.name), |ui| {
                            if !p.last_action.is_empty() {
                                ui.label(format!(
                                    "last action: {} {}",
                                    p.last_action,
                                    crate::pr_dialog::since(&p.last_action_at, now)
                                ));
                            }
                            for c in conversations.iter().map(|(_, c)| c).filter(|c| {
                                c.status == ConvStatus::Open
                                    && c.taken_by
                                        .as_ref()
                                        .is_some_and(|t| t.name.eq_ignore_ascii_case(&p.name))
                            }) {
                                let turn = if c.waiting_for_agent() {
                                    "working on it"
                                } else {
                                    "waiting for you"
                                };
                                ui.horizontal(|ui| {
                                    ui.colored_label(BLUE, &c.id);
                                    ui.label(&c.title);
                                    ui.weak(format!("({turn})"));
                                });
                            }
                            if !p.cwd.is_empty() {
                                ui.weak(format!("runs in {} (pid {})", p.cwd, p.pid));
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
            });
        self.open = open;
    }
}
