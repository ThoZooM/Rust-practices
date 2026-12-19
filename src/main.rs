#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod document;
#[cfg(windows)]
mod print;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([900.0, 620.0])
            .with_min_inner_size([570.0, 360.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Текстовый редактор",
        options,
        Box::new(|creation| {
            creation.egui_ctx.set_visuals(eframe::egui::Visuals::dark());
            Ok(Box::new(app::Editor::default()))
        }),
    )
}
