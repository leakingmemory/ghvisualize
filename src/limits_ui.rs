// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Claude Code plan usage: small 5-hour and weekly meters in the menu bar,
//! from the file `ghvisualize-agent statusline` keeps (see
//! `claude_limits`), and a window with the details and how to connect
//! Claude Code. ghvisualize never changes Claude Code's settings itself.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, RichText};

use crate::claude_limits::{self, Kind, Limits, Window};

/// How often the file's modification time is checked.
const SCAN_EVERY: Duration = Duration::from_secs(5);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const RED: Color32 = Color32::from_rgb(220, 60, 60);
/// Usage (percent) from which a bar turns orange, and red.
const WARN_AT: f64 = 75.0;
const CRITICAL_AT: f64 = 90.0;
const BAR_WIDTH: f32 = 44.0;
const BAR_HEIGHT: f32 = 8.0;

#[derive(Default)]
pub struct ClaudeLimitsView {
    limits: Option<Limits>,
    /// The file last read, with its modification time then.
    source: Option<(PathBuf, SystemTime)>,
    /// Why that file could not be read (the previous numbers stay).
    error: Option<String>,
    scanned: Option<Instant>,
    /// The local time zone; None when it is unknown (times are then UTC).
    tz: Option<jiff::tz::TimeZone>,
    pub open: bool,
}

impl ClaudeLimitsView {
    /// Re-read the file when it changed (checked every few seconds).
    pub fn scan_if_due(&mut self, ctx: &egui::Context) {
        if self.scanned.is_none_or(|t| t.elapsed() >= SCAN_EVERY) {
            self.scanned = Some(Instant::now());
            self.scan();
        }
        // Also moves the countdowns and the "stale" state along.
        ctx.request_repaint_after(SCAN_EVERY);
    }

    fn scan(&mut self) {
        self.tz = jiff::tz::TimeZone::try_system().ok();
        let newest = claude_limits::candidate_paths()
            .into_iter()
            .filter_map(|p| {
                let t = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
                Some((p, t))
            })
            .max_by_key(|(_, t)| *t);
        if newest == self.source {
            return;
        }
        match &newest {
            None => {
                self.limits = None;
                self.error = None;
            }
            Some((path, _)) => match Limits::load(path) {
                Ok(l) => {
                    self.limits = l;
                    self.error = None;
                }
                Err(e) => self.error = Some(format!("{e:#}")),
            },
        }
        self.source = newest;
    }

    pub fn has_data(&self) -> bool {
        self.limits.is_some()
    }

    /// The meters for the menu bar; nothing when no window is current.
    /// Hover for details, click for the window. Returns whether it showed
    /// anything.
    pub fn indicator(&mut self, ui: &mut egui::Ui) -> bool {
        let now = claude_limits::now();
        let Some(limits) = &self.limits else {
            return false;
        };
        let shown = limits.visible(now);
        if shown.is_empty() {
            return false;
        }
        let stale = limits.is_stale(now);
        let visuals = ui.visuals().clone();
        let font = egui::TextStyle::Body.resolve(ui.style());
        let painter = ui.painter().clone();
        let text = |s: String, color: Color32| painter.layout_no_wrap(s, font.clone(), color);
        let value_color = if stale {
            visuals.weak_text_color()
        } else {
            visuals.text_color()
        };
        let gap = 4.0;
        let meter_gap = 10.0;
        let meters: Vec<(Arc<egui::Galley>, f32, Color32, Arc<egui::Galley>)> = shown
            .iter()
            .map(|(kind, w)| {
                let fill = if stale {
                    visuals.weak_text_color()
                } else {
                    fill_for(w, &visuals)
                };
                (
                    text(kind.short().into(), visuals.weak_text_color()),
                    w.fraction(),
                    fill,
                    text(claude_limits::percent(w.used_percentage), value_color),
                )
            })
            .collect();
        let age = stale.then(|| {
            text(
                format!(
                    "({})",
                    crate::pr_dialog::age((now - limits.updated_at).max(0) as u64)
                ),
                visuals.weak_text_color(),
            )
        });
        let mut width: f32 = meters
            .iter()
            .map(|(l, _, _, v)| l.size().x + gap + BAR_WIDTH + gap + v.size().x)
            .sum::<f32>()
            + meter_gap * (meters.len() - 1) as f32;
        if let Some(a) = &age {
            width += gap + a.size().x;
        }
        let height = ui.spacing().interact_size.y;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
        if ui.is_rect_visible(rect) {
            let mut x = rect.left();
            let mid = rect.center().y;
            let put = |g: &Arc<egui::Galley>, x: &mut f32| {
                let pos = egui::pos2(*x, mid - g.size().y / 2.0);
                painter.galley(pos, g.clone(), visuals.text_color());
                *x += g.size().x;
            };
            for (i, (label, fraction, fill, value)) in meters.iter().enumerate() {
                if i > 0 {
                    x += meter_gap;
                }
                put(label, &mut x);
                x += gap;
                let track = egui::Rect::from_min_size(
                    egui::pos2(x, mid - BAR_HEIGHT / 2.0),
                    egui::vec2(BAR_WIDTH, BAR_HEIGHT),
                );
                painter.rect_filled(track, 2.0, visuals.widgets.inactive.bg_fill);
                if *fraction > 0.0 {
                    let mut bar = track;
                    bar.set_width((BAR_WIDTH * fraction).max(2.0));
                    painter.rect_filled(bar, 2.0, *fill);
                }
                x += BAR_WIDTH + gap;
                put(value, &mut x);
            }
            if let Some(a) = &age {
                x += gap;
                put(a, &mut x);
            }
        }
        let summary: Vec<String> = shown
            .iter()
            .map(|(k, w)| format!("{} {}", k.long(), claude_limits::percent(w.used_percentage)))
            .collect();
        let summary = format!("Claude Code plan usage: {}", summary.join(", "));
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, summary.clone()));
        let tz = self.tz.clone();
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let response = response.on_hover_ui(|ui| {
            details(ui, limits, tz.as_ref(), now);
            ui.add_space(4.0);
            ui.weak("Click for details and setup.");
        });
        if response.clicked() {
            self.open = !self.open;
        }
        true
    }

    /// The window: current usage, and how to connect Claude Code.
    pub fn window(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let now = claude_limits::now();
        let mut open = self.open;
        egui::Window::new("Claude Code usage")
            .id(egui::Id::unique("claude-limits-window"))
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .default_width(460.0)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                match &self.limits {
                    Some(l) if !l.visible(now).is_empty() => {
                        details(ui, l, self.tz.as_ref(), now);
                        ui.add_space(4.0);
                        ui.weak(
                            "Usage elsewhere (claude.ai, the Claude apps) counts too; it \
                             shows here after Claude Code's next response.",
                        );
                    }
                    Some(l) => {
                        ui.label(
                            "The windows Claude Code reported last have reset. Claude Code's \
                             next response brings the new ones.",
                        );
                        if l.updated_at > 0 {
                            ui.weak(format!(
                                "Last update {}.",
                                crate::pr_dialog::age((now - l.updated_at).max(0) as u64)
                            ));
                        }
                    }
                    None => {
                        ui.label("No usage from Claude Code yet.");
                    }
                }
                if let Some(e) = &self.error {
                    ui.colored_label(RED, e);
                }
                ui.separator();
                ui.label(RichText::new("Connecting Claude Code").strong());
                ui.label(
                    "Claude Code passes your plan's usage (claude.ai Pro, Max and Ultra, \
                     after a session's first response) to its status line command. Make \
                     ghvisualize-agent that command: add this to ~/.claude/settings.json, \
                     inside the top-level { } (mind the commas):",
                );
                let snippet = snippet();
                ui.add(
                    egui::TextEdit::multiline(&mut snippet.as_str())
                        .code_editor()
                        .desired_rows(4)
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal(|ui| {
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(snippet.clone());
                    }
                    ui.weak("ghvisualize does not change Claude Code's settings itself.");
                });
                ui.add_space(4.0);
                ui.weak(
                    "Claude Code shows the command's line (model, context, 5h and 7d \
                     usage) and runs it on each response. Already have a status line? \
                     `ghvisualize-agent statusline --help` shows how to pass its input on.",
                );
                if let Some(p) = claude_limits::state_path() {
                    ui.weak(format!("File: {}", p.display()));
                }
            });
        self.open = open;
    }
}

/// The bar's color: the accent, orange from 75%, red from 90%.
fn fill_for(w: &Window, visuals: &egui::Visuals) -> Color32 {
    if w.used_percentage >= CRITICAL_AT {
        RED
    } else if w.used_percentage >= WARN_AT {
        ORANGE
    } else {
        visuals.selection.bg_fill
    }
}

/// "resets in 2h 14m, at 15:30".
fn reset_text(w: &Window, tz: Option<&jiff::tz::TimeZone>, now: i64) -> String {
    let utc = jiff::tz::TimeZone::UTC;
    let at = claude_limits::clock(w.resets_at, now, tz.unwrap_or(&utc));
    let zone = if tz.is_some() { "" } else { " UTC" };
    format!(
        "resets in {}, {at}{zone}",
        claude_limits::duration(w.resets_at - now)
    )
}

/// A table of the current windows, and how old the numbers are.
fn details(ui: &mut egui::Ui, limits: &Limits, tz: Option<&jiff::tz::TimeZone>, now: i64) {
    let stale = limits.is_stale(now);
    ui.label(RichText::new("Claude Code plan usage").strong());
    egui::Grid::new("claude-limits")
        .num_columns(3)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            for (kind, w) in limits.visible(now) {
                ui.label(kind.long());
                let mut text = claude_limits::percent(w.used_percentage);
                if let (Kind::Spend, Some(used), Some(limit)) = (kind, w.used_usd, w.limit_usd) {
                    text = format!(
                        "{text}: {} of {}",
                        claude_limits::dollars(used),
                        claude_limits::dollars(limit)
                    );
                    if let Some(p) = &w.period {
                        text.push_str(&format!(" ({p})"));
                    }
                }
                let fill = if stale {
                    ui.visuals().weak_text_color()
                } else {
                    fill_for(w, ui.visuals())
                };
                ui.add(
                    egui::ProgressBar::new(w.fraction())
                        .desired_width(160.0)
                        .fill(fill)
                        .text(text),
                );
                ui.label(reset_text(w, tz, now));
                ui.end_row();
            }
        });
    let age = crate::pr_dialog::age((now - limits.updated_at).max(0) as u64);
    if stale {
        ui.colored_label(
            ORANGE,
            format!("Stale: updated {age}. No Claude Code session has had a response since."),
        );
    } else {
        ui.weak(format!("Updated {age}, from Claude Code's status line."));
    }
}

/// The command that runs `ghvisualize-agent statusline` in this
/// installation: through Flatpak or the snap when the app runs there, else
/// the tool next to this program, else from PATH.
pub fn bridge_command() -> String {
    if let Ok(id) = std::env::var("FLATPAK_ID") {
        return format!("flatpak run --command=ghvisualize-agent {id} statusline");
    }
    if let Ok(snap) = std::env::var("SNAP_INSTANCE_NAME") {
        return format!("{snap}.agent statusline");
    }
    let name = if cfg!(windows) {
        "ghvisualize-agent.exe"
    } else {
        "ghvisualize-agent"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(name)))
        .filter(|p| p.is_file())
        .map(|p| format!("{} statusline", shell_word(&p)))
        .unwrap_or_else(|| "ghvisualize-agent statusline".into())
}

/// A path as one word for the shell Claude Code runs the command in (Git
/// Bash on Windows, which needs forward slashes).
fn shell_word(p: &Path) -> String {
    let mut s = p.to_string_lossy().into_owned();
    if cfg!(windows) {
        s = s.replace('\\', "/");
    }
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c))
    {
        s
    } else if cfg!(windows) {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The `statusLine` entry for Claude Code's settings.
pub fn snippet() -> String {
    snippet_for(&bridge_command())
}

fn snippet_for(command: &str) -> String {
    let command = serde_json::to_string(command).unwrap_or_default();
    format!("\"statusLine\": {{\n  \"type\": \"command\",\n  \"command\": {command}\n}}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_limits::RateLimits;

    #[test]
    fn snippet_is_valid_settings_json() {
        for cmd in [
            "ghvisualize-agent statusline",
            r#"'/opt/my "apps"/x' statusline"#,
        ] {
            let v: serde_json::Value =
                serde_json::from_str(&format!("{{{}}}", snippet_for(cmd))).unwrap();
            assert_eq!(v["statusLine"]["type"], "command");
            assert_eq!(v["statusLine"]["command"], cmd);
        }
        assert!(snippet().contains("statusline\""));
    }

    #[test]
    fn quotes_paths_for_the_shell() {
        assert_eq!(
            shell_word(Path::new("/usr/local/bin/ghvisualize-agent")),
            "/usr/local/bin/ghvisualize-agent"
        );
        if !cfg!(windows) {
            assert_eq!(shell_word(Path::new("/a b/it's")), r"'/a b/it'\''s'");
        }
    }

    fn view_with(limits: Option<Limits>) -> ClaudeLimitsView {
        ClaudeLimitsView {
            limits,
            tz: Some(jiff::tz::TimeZone::UTC),
            ..ClaudeLimitsView::default()
        }
    }

    fn sample(updated_ago: i64) -> Limits {
        let now = claude_limits::now();
        Limits {
            version: 1,
            updated_at: now - updated_ago,
            rate_limits: RateLimits {
                five_hour: Some(Window::new(42.0, now + 8000)),
                seven_day: Some(Window::new(91.0, now + 300_000)),
                spend_limit: None,
            },
            sessions: Default::default(),
        }
    }

    /// Lay out the menu bar and the window frame after frame without a
    /// window system; returns the indicator's result, its width, and
    /// whether egui was left idle.
    fn run(view: &mut ClaudeLimitsView) -> (bool, f32, bool) {
        let ctx = egui::Context::default();
        let mut result = (false, 0.0, false);
        for frame in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                time: Some(frame as f64),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::top("menu").show(ui, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let before = ui.min_rect().width();
                        let shown = view.indicator(ui);
                        result.0 = shown;
                        result.1 = ui.min_rect().width() - before;
                    });
                });
                view.window(ui.ctx());
            });
            out.textures_delta.clear();
            result.2 = out
                .viewport_output
                .values()
                .all(|v| v.repaint_delay > Duration::from_secs(1));
        }
        result
    }

    #[test]
    fn shows_meters_when_there_is_data() {
        let mut view = view_with(Some(sample(60)));
        let (shown, width, idle) = run(&mut view);
        assert!(shown);
        assert!(width > 2.0 * BAR_WIDTH, "{width}");
        assert!(idle);
        // Stale numbers still show, with their age.
        let mut stale = view_with(Some(sample(2 * 3600)));
        let (shown, stale_width, _) = run(&mut stale);
        assert!(shown);
        assert!(stale_width > width);
    }

    #[test]
    fn shows_nothing_without_data_or_after_the_resets() {
        let mut view = view_with(None);
        assert!(!run(&mut view).0);
        let mut l = sample(60);
        let now = claude_limits::now();
        l.rate_limits.five_hour = Some(Window::new(50.0, now - 1));
        l.rate_limits.seven_day = None;
        let mut view = view_with(Some(l));
        assert!(!run(&mut view).0);
    }

    #[test]
    fn window_lays_out_with_and_without_data() {
        for limits in [None, Some(sample(60)), Some(sample(4 * 3600))] {
            let mut view = view_with(limits);
            view.open = true;
            let (_, _, idle) = run(&mut view);
            assert!(view.open);
            assert!(idle);
        }
    }
}
