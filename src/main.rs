mod app;
mod backend;
mod config;
mod model;

fn main() -> eframe::Result {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("ghvisualize")
        .with_app_id("ghvisualize")
        .with_inner_size([1350.0, 600.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native("ghvisualize", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
