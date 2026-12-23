// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Copying text out of the dialogs. Text in labels is selected with the
//! mouse (drag, double-click a word, triple-click a line, shift-click to
//! extend; across labels too) and copied with Ctrl+C, which is egui's own
//! label selection. A right-click in egui ends a selection, so the
//! right-click menus and buttons here copy a whole text instead.

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, Response, Ui, WidgetText};

/// Labels in `ui` can be selected, whatever the style says.
pub fn selectable(ui: &mut Ui) {
    ui.style_mut().interaction.selectable_labels = true;
}

/// A label with a right-click menu entry `what` that copies `text`.
pub fn label(ui: &mut Ui, shown: impl Into<WidgetText>, what: &str, text: &str) -> Response {
    let response = ui.label(shown);
    menu(&response, what, text);
    response
}

/// A right-click menu on `response` with an entry `what` that copies `text`.
pub fn menu(response: &Response, what: &str, text: &str) {
    response.context_menu(|ui| menu_contents(ui, what, text));
}

fn menu_contents(ui: &mut Ui, what: &str, text: &str) {
    if ui.button(what).clicked() {
        ui.ctx().copy_text(text.to_owned());
        ui.close();
    }
    let copy = ui
        .ctx()
        .format_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::C));
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!("To copy a part, select it and press {copy}")).weak(),
        )
        .selectable(false),
    );
}

/// A small button that copies `text`.
pub fn button(ui: &mut Ui, hover: &str, text: &str) -> Response {
    let response = ui.small_button("📋").on_hover_text(hover);
    if response.clicked() {
        ui.ctx().copy_text(text.to_owned());
    }
    response
}

/// Driving dialogs without a window: frames with mouse input, finding
/// widgets by their text (through the accessibility tree), and what was put
/// on the clipboard.
#[cfg(test)]
pub mod testing {
    use eframe::egui::{self, Event, FullOutput, PointerButton, Pos2, Rect};

    pub struct Harness {
        pub ctx: egui::Context,
        frame: u32,
    }

    impl Harness {
        pub fn new() -> Self {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            Self { ctx, frame: 0 }
        }

        /// One frame, a tenth of a second after the last.
        pub fn run(
            &mut self,
            events: Vec<Event>,
            show: &mut dyn FnMut(&egui::Context),
        ) -> FullOutput {
            self.frame += 1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 800.0))),
                time: Some(self.frame as f64 * 0.1),
                events,
                ..Default::default()
            };
            let mut out = self.ctx.run_ui(input, |ui| {
                show(ui.ctx());
                egui::CentralPanel::default().show(ui, |ui| ui.label("main window"));
            });
            out.textures_delta.clear();
            out
        }

        /// A few frames without input, for the layout to settle; the last
        /// frame's output.
        pub fn idle(&mut self, show: &mut dyn FnMut(&egui::Context)) -> FullOutput {
            for _ in 0..4 {
                self.run(Vec::new(), show);
            }
            self.run(Vec::new(), show)
        }

        /// Where the widget whose text contains `text` is, after the layout
        /// settled.
        pub fn find(&mut self, text: &str, show: &mut dyn FnMut(&egui::Context)) -> Rect {
            let out = self.idle(show);
            find(&out, text).unwrap_or_else(|| panic!("nothing shows {text:?}"))
        }

        /// Press `button` at `pos` and let go; the frames after it settle.
        pub fn click(
            &mut self,
            pos: Pos2,
            button: PointerButton,
            show: &mut dyn FnMut(&egui::Context),
        ) -> Vec<FullOutput> {
            let mut outs = vec![
                self.run(vec![Event::PointerMoved(pos)], show),
                self.run(vec![press(pos, button, true)], show),
                self.run(vec![press(pos, button, false)], show),
            ];
            outs.push(self.idle(show));
            outs
        }

        /// Drag with the primary button from `from` to `to`.
        pub fn drag(&mut self, from: Pos2, to: Pos2, show: &mut dyn FnMut(&egui::Context)) {
            let mid = from + (to - from) * 0.5;
            self.run(vec![Event::PointerMoved(from)], show);
            self.run(vec![press(from, PointerButton::Primary, true)], show);
            self.run(vec![Event::PointerMoved(mid)], show);
            self.run(vec![Event::PointerMoved(to)], show);
            self.run(vec![press(to, PointerButton::Primary, false)], show);
            self.idle(show);
        }

        /// What Ctrl+C copies now.
        pub fn copy(&mut self, show: &mut dyn FnMut(&egui::Context)) -> Option<String> {
            copied(&[self.run(vec![Event::Copy], show)])
        }
    }

    fn press(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        }
    }

    /// The widget whose label or text contains `text`.
    pub fn find(out: &FullOutput, text: &str) -> Option<Rect> {
        let update = out.platform_output.accesskit_update.as_ref()?;
        update.nodes.iter().find_map(|(_, node)| {
            let shows = |s: Option<&str>| s.is_some_and(|s| s.contains(text));
            if !shows(node.label()) && !shows(node.value()) {
                return None;
            }
            let b = node.bounds()?;
            Some(Rect::from_min_max(
                egui::pos2(b.x0 as f32, b.y0 as f32),
                egui::pos2(b.x1 as f32, b.y1 as f32),
            ))
        })
    }

    /// The text put on the clipboard in these frames, if any.
    pub fn copied(outs: &[FullOutput]) -> Option<String> {
        outs.iter()
            .flat_map(|o| &o.platform_output.commands)
            .find_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t.clone()),
                _ => None,
            })
    }

    /// Selecting from the start of a text, part of the way into it.
    pub fn part_of(rect: Rect) -> (Pos2, Pos2) {
        let from = rect.left_center() + egui::vec2(1.0, 0.0);
        (from, from + egui::vec2(rect.width() * 0.4, 0.0))
    }
}
