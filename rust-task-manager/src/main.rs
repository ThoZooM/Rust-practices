#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod audit;
mod network;
mod windows;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 730.0])
            .with_min_inner_size([780.0, 510.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Диспетчер процессов",
        options,
        Box::new(|creation| {
            creation.egui_ctx.set_visuals(eframe::egui::Visuals::dark());
            Ok(Box::new(app::TaskManager::new()))
        }),
    )
}
