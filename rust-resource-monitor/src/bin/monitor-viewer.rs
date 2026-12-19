#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::{
    env,
    path::PathBuf,
    time::{Duration, Instant},
};

use chrono::Local;
use eframe::egui::{self, Color32, RichText, Stroke, pos2, vec2};
use rust_resource_monitor::{
    installed_journal,
    journal::{Entry, Level, Sample, percent, read_recent},
};

const REFRESH: Duration = Duration::from_secs(2);
const MIB: f64 = 1_048_576.0;

fn main() -> eframe::Result<()> {
    let path = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(installed_journal);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 700.0])
            .with_min_inner_size([560.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Монитор системных ресурсов",
        options,
        Box::new(|creation| {
            creation.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(Viewer {
                path,
                entries: Vec::new(),
                error: None,
                last_refresh: None,
            }))
        }),
    )
}

struct Viewer {
    path: PathBuf,
    entries: Vec<Entry>,
    error: Option<String>,
    last_refresh: Option<Instant>,
}

impl eframe::App for Viewer {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self
            .last_refresh
            .is_none_or(|last| last.elapsed() >= REFRESH)
        {
            self.last_refresh = Some(Instant::now());
            match read_recent(&self.path) {
                Ok(entries) => {
                    self.entries = entries;
                    self.error = None;
                }
                Err(error) => {
                    self.entries.clear();
                    self.error = Some(format!("Журнал недоступен. {error:#}"));
                }
            }
        }
        ctx.request_repaint_after(REFRESH);

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Монитор системных ресурсов");
                ui.label(self.path.display().to_string());
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    return;
                }
                let mut samples: Vec<_> = self
                    .entries
                    .iter()
                    .rev()
                    .filter_map(|entry| match entry {
                        Entry::Sample { time, data } => Some((time, data)),
                        Entry::Event { .. } => None,
                    })
                    .take(120)
                    .collect();
                samples.reverse();

                if let Some((time, sample)) = samples.last() {
                    ui.label(format!(
                        "Последний замер: {}",
                        time.with_timezone(&Local).format("%d.%m.%Y %H:%M:%S")
                    ));
                    measurements(ui, sample);
                    if samples.len() > 1 {
                        ui.add_space(10.0);
                        let cpu: Vec<_> = samples
                            .iter()
                            .map(|(_, sample)| sample.cpu_percent)
                            .collect();
                        let memory: Vec<_> = samples
                            .iter()
                            .map(|(_, sample)| percent(sample.memory_used, sample.memory_total))
                            .collect();
                        chart(ui, "Процессор", &cpu, Color32::from_rgb(99, 197, 250));
                        chart(ui, "Память", &memory, Color32::from_rgb(168, 218, 145));
                    }
                } else {
                    ui.label("Пока нет замеров.");
                }
                ui.add_space(10.0);
                ui.heading("События журнала");
                let mut events = self
                    .entries
                    .iter()
                    .rev()
                    .filter_map(|entry| match entry {
                        Entry::Event {
                            time,
                            level,
                            message,
                        } => Some((time, level, message)),
                        Entry::Sample { .. } => None,
                    })
                    .take(50)
                    .peekable();
                if events.peek().is_none() {
                    ui.label("Пока нет событий.");
                }
                for (time, level, message) in events {
                    let color = match level {
                        Level::Info => ui.visuals().text_color(),
                        Level::Warning => ui.visuals().warn_fg_color,
                        Level::Error => ui.visuals().error_fg_color,
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            time.with_timezone(&Local)
                                .format("%d.%m %H:%M:%S")
                                .to_string(),
                        );
                        ui.label(RichText::new(message).color(color));
                    });
                }
            });
        });
    }
}

fn measurements(ui: &mut egui::Ui, data: &Sample) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("Процессор {:.1}%", data.cpu_percent));
        ui.separator();
        ui.strong(format!(
            "Память {:.1}%",
            percent(data.memory_used, data.memory_total)
        ));
        ui.separator();
        ui.label(format!(
            "Сеть ↓ {:.2} / ↑ {:.2} МиБ/с",
            data.network_rx_per_second / MIB,
            data.network_tx_per_second / MIB
        ));
    });
    ui.heading("Диски");
    for disk in &data.disks {
        let used = percent(disk.used, disk.total);
        ui.horizontal(|ui| {
            ui.label(&disk.mount);
            ui.add(
                egui::ProgressBar::new((used / 100.0) as f32)
                    .desired_width(160.0)
                    .show_percentage(),
            );
            ui.label(format!(
                "{:.1} из {:.1} ГиБ",
                disk.used as f64 / (MIB * 1024.0),
                disk.total as f64 / (MIB * 1024.0)
            ));
        });
    }
    if data.disks.is_empty() {
        ui.label("Нет доступных дисковых томов.");
    }
}

fn chart(ui: &mut egui::Ui, label: &str, values: &[f64], color: Color32) {
    let average = values.iter().sum::<f64>() / values.len() as f64;
    let peak = values.iter().copied().fold(0.0, f64::max);
    ui.label(format!(
        "{label} · {} замеров · среднее {average:.1}% · пик {peak:.1}%",
        values.len()
    ));
    let (response, painter) =
        ui.allocate_painter(vec2(ui.available_width(), 70.0), egui::Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    painter.hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );
    let points = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            pos2(
                rect.left() + rect.width() * index as f32 / (values.len() - 1) as f32,
                rect.bottom() - rect.height() * (value.clamp(0.0, 100.0) / 100.0) as f32,
            )
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.0_f32, color)));
}
