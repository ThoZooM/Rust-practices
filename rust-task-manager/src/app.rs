use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use eframe::egui::{self, Color32, RichText, Stroke, pos2, vec2};
use sysinfo::{CpuRefreshKind, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::{
    audit::{self, Audit},
    windows::{self, Details, PRIORITIES, ProcessId, ProcessIdentity},
};

const INTERVAL: Duration = Duration::from_secs(1);
const BYTES_PER_MB: f64 = 1_000_000.0;

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Cpu,
    Memory,
    Name,
    Pid,
}

struct Row {
    key: ProcessId,
    name: String,
    path: Option<PathBuf>,
    cpu: f32,
    memory: f64,
    read: u64,
    written: u64,
}

struct Selection {
    key: ProcessId,
    name: String,
    identity: Option<ProcessIdentity>,
    priority: Option<u32>,
    history: VecDeque<(f32, f64)>,
}

struct TaskManagerStatus {
    text: String,
    error: bool,
}

enum DetailState {
    Empty,
    Loading(Receiver<Result<Details>>),
    Ready(Result<Details>),
}

enum Dialog {
    Terminate(ProcessIdentity, u32, String),
    Launch(PathBuf, String),
}

pub struct TaskManager {
    system: System,
    rows: Vec<Row>,
    selection: Option<Selection>,
    query: String,
    sort: Sort,
    refreshed: Option<Instant>,
    elevated: bool,
    status: Option<TaskManagerStatus>,
    detail_state: DetailState,
    handle_tool: Option<PathBuf>,
    dialog: Option<Dialog>,
}

impl TaskManager {
    pub fn new() -> Self {
        let mut system = System::new();
        system.refresh_cpu_list(CpuRefreshKind::nothing());
        Self {
            system,
            rows: Vec::new(),
            selection: None,
            query: String::new(),
            sort: Sort::Cpu,
            refreshed: None,
            elevated: windows::is_elevated(),
            status: None,
            detail_state: DetailState::Empty,
            handle_tool: None,
            dialog: None,
        }
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(TaskManagerStatus {
            text: text.into(),
            error,
        });
    }

    fn refresh(&mut self) {
        if self.refreshed.is_some_and(|last| last.elapsed() < INTERVAL) {
            return;
        }
        let refreshes = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_disk_usage()
            .with_exe(UpdateKind::OnlyIfNotSet);
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, refreshes);
        let cores = self.system.cpus().len().max(1) as f32;
        self.rows = self
            .system
            .processes()
            .values()
            .map(|process| {
                let disk = process.disk_usage();
                Row {
                    key: ProcessId {
                        pid: process.pid().as_u32(),
                        started: process.start_time(),
                    },
                    name: process.name().to_string_lossy().into_owned(),
                    path: process.exe().map(|path| path.to_owned()),
                    cpu: (process.cpu_usage() / cores).clamp(0.0, 100.0),
                    memory: process.memory() as f64 / BYTES_PER_MB,
                    read: disk.total_read_bytes,
                    written: disk.total_written_bytes,
                }
            })
            .collect();

        if let Some(selected) = &mut self.selection
            && let Some(row) = self.rows.iter().find(|row| row.key == selected.key)
        {
            if selected.history.len() == 60 {
                selected.history.pop_front();
            }
            selected.history.push_back((row.cpu, row.memory));
        }
        self.sort_rows();
        self.refreshed = Some(Instant::now());
    }

    fn sort_rows(&mut self) {
        self.rows.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Cpu => b.cpu.total_cmp(&a.cpu),
                Sort::Memory => b.memory.total_cmp(&a.memory),
                Sort::Pid => a.key.pid.cmp(&b.key.pid),
                Sort::Name => a.name.cmp(&b.name),
            };
            order.then_with(|| a.key.pid.cmp(&b.key.pid))
        });
    }

    fn select(&mut self, key: ProcessId) {
        if self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.key == key)
        {
            return;
        }
        let Some(row) = self.rows.iter().find(|row| row.key == key) else {
            return;
        };
        let mut selection = Selection {
            key,
            name: row.name.clone(),
            identity: None,
            priority: None,
            history: VecDeque::from([(row.cpu, row.memory)]),
        };
        match key.identify() {
            Ok(identity) => {
                selection.identity = Some(identity);
                selection.priority = identity.priority().ok();
                self.status = None;
            }
            Err(error) => self.set_status(format!("{error:#}"), true),
        }
        self.selection = Some(selection);
        self.detail_state = DetailState::Empty;
    }

    fn request_details(&mut self, identity: ProcessIdentity, ctx: &egui::Context) {
        let files = self.handle_tool.clone();
        let ctx = ctx.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(identity.details(files.as_deref()));
            ctx.request_repaint();
        });
        self.detail_state = DetailState::Loading(receiver);
    }

    fn receive_details(&mut self) {
        let DetailState::Loading(receiver) = &self.detail_state else {
            return;
        };
        match receiver.try_recv() {
            Ok(result) => self.detail_state = DetailState::Ready(result),
            Err(TryRecvError::Disconnected) => {
                self.detail_state =
                    DetailState::Ready(Err(anyhow::anyhow!("Поток сбора сведений остановился")))
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn change_priority(&mut self, identity: ProcessIdentity, pid: u32, name: &str, value: u32) {
        let result = (|| -> Result<bool> {
            let previous = identity.priority()?;
            if previous == value {
                return Ok(false);
            }
            let mut audit = Audit::open().context("Действие требует доступного журнала")?;
            identity.set_priority(value)?;
            let info = format!(
                "{} → {}",
                windows::priority_name(previous),
                windows::priority_name(value)
            );
            audit
                .record(pid, name, "priority_changed", &info)
                .context("Приоритет изменён, но запись в журнал не удалась")?;
            Ok(true)
        })();
        if let Some(selection) = &mut self.selection {
            selection.priority = identity.priority().ok();
        }
        match result {
            Ok(true) => self.set_status(format!("Приоритет PID {pid} изменён"), false),
            Ok(false) => self.set_status("Этот приоритет уже установлен", false),
            Err(error) => self.set_status(format!("{error:#}"), true),
        }
    }

    fn terminate(&mut self, identity: ProcessIdentity, pid: u32, name: &str) {
        let result = (|| -> Result<()> {
            let mut audit = Audit::open().context("Действие требует доступного журнала")?;
            identity.terminate()?;
            audit
                .record(pid, name, "terminated", "Завершение подтверждено Windows")
                .context("Процесс завершён, но запись в журнал не удалась")?;
            Ok(())
        })();
        self.refreshed = None;
        match result {
            Ok(()) => self.set_status(format!("Процесс PID {pid} завершён"), false),
            Err(error) => self.set_status(format!("{error:#}"), true),
        }
    }

    fn toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Поиск по имени или PID")
                        .desired_width(220.0),
                );
                if ui.button("Запустить программу…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("Программы", &["exe"])
                        .pick_file()
                {
                    self.dialog = Some(Dialog::Launch(path, String::new()));
                }
                if self.elevated {
                    ui.label("Права администратора");
                } else if ui.button("Открыть от администратора…").clicked()
                {
                    match windows::elevate() {
                        Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(error) => self.set_status(format!("{error:#}"), true),
                    }
                }
            });
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(status) = &self.status {
                    let color = if status.error {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.colored_label(color, &status.text);
                    ui.separator();
                }
                if let Ok(path) = audit::path() {
                    ui.label(format!("Журнал действий: {}", path.display()));
                }
            });
        });
    }

    fn process_list(&mut self, ctx: &egui::Context) {
        let mut picked = None;
        egui::CentralPanel::default().show(ctx, |ui| {
            let mut sort = self.sort;
            ui.horizontal(|ui| {
                ui.label("Сортировка");
                ui.selectable_value(&mut sort, Sort::Cpu, "CPU");
                ui.selectable_value(&mut sort, Sort::Memory, "Память");
                ui.selectable_value(&mut sort, Sort::Name, "Имя");
                ui.selectable_value(&mut sort, Sort::Pid, "PID");
            });
            if sort != self.sort {
                self.sort = sort;
                self.sort_rows();
            }

            let query = self.query.trim();
            let pid = query.parse::<u32>().ok();
            let name = query.to_lowercase();
            let filtered: Vec<_> = self
                .rows
                .iter()
                .filter(|row| {
                    query.is_empty()
                        || pid == Some(row.key.pid)
                        || row.name.to_lowercase().contains(&name)
                })
                .collect();
            ui.label(format!(
                "Процессы: {} из {}",
                filtered.len(),
                self.rows.len()
            ));
            let widths = [(ui.available_width() - 230.0).max(85.0), 62.0, 65.0, 78.0];
            ui.separator();
            ui.horizontal(|ui| {
                for (width, label) in widths.into_iter().zip(["Имя", "PID", "CPU", "Память"])
                {
                    ui.add_sized(
                        [width, 18.0],
                        egui::Label::new(RichText::new(label).strong()).truncate(),
                    );
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().show_rows(ui, 22.0, filtered.len(), |ui, range| {
                for index in range {
                    let row = filtered[index];
                    let selected = self
                        .selection
                        .as_ref()
                        .is_some_and(|current| current.key == row.key);
                    let labels = [
                        row.name.clone(),
                        row.key.pid.to_string(),
                        format!("{:.1} %", row.cpu),
                        format!("{:.1} МБ", row.memory),
                    ];
                    ui.horizontal(|ui| {
                        for (width, label) in widths.into_iter().zip(labels) {
                            if ui
                                .add_sized(
                                    [width, 22.0],
                                    egui::Button::new(label).selected(selected).truncate(),
                                )
                                .on_hover_text(&row.name)
                                .clicked()
                            {
                                picked = Some(row.key);
                            }
                        }
                    });
                }
            });
        });
        if let Some(key) = picked {
            self.select(key);
        }
    }

    fn inspector(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("details")
            .default_width(430.0)
            .width_range(345.0..=560.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let Some(selection) = &self.selection else {
                        ui.heading("Сведения о процессе");
                        ui.label("Выберите процесс в списке.");
                        return;
                    };
                    let key = selection.key;
                    let name = selection.name.clone();
                    let identity = selection.identity;
                    let row = self.rows.iter().find(|row| row.key == key);
                    ui.heading(&name);
                    ui.label(format!("PID {}", key.pid));
                    let Some(row) = row else {
                        ui.label("Процесс завершён.");
                        return;
                    };
                    if let Some(path) = &row.path {
                        ui.label(path.display().to_string());
                    }
                    ui.label(format!("CPU {:.1}% · Память {:.1} МБ", row.cpu, row.memory));
                    ui.label(format!(
                        "Ввод-вывод с запуска: чтение {:.1} МБ · запись {:.1} МБ",
                        row.read as f64 / BYTES_PER_MB,
                        row.written as f64 / BYTES_PER_MB
                    ));
                    let cpu: Vec<_> = selection.history.iter().map(|sample| sample.0).collect();
                    let memory: Vec<_> = selection
                        .history
                        .iter()
                        .map(|sample| sample.1 as f32)
                        .collect();
                    chart(ui, "CPU", &cpu, 100.0, Color32::from_rgb(99, 197, 250));
                    let upper = memory.iter().copied().fold(1.0, f32::max);
                    chart(
                        ui,
                        "Память, МБ",
                        &memory,
                        upper,
                        Color32::from_rgb(168, 218, 145),
                    );

                    let Some(identity) = identity else {
                        ui.label("Windows ограничивает доступ к этому процессу.");
                        return;
                    };
                    let mut priority = selection.priority;
                    let current = priority.map_or("Недоступен", windows::priority_name);
                    let control_enabled = key.pid > 4 && key.pid != std::process::id();
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(control_enabled, |ui| {
                            egui::ComboBox::from_id_salt("priority")
                                .selected_text(current)
                                .show_ui(ui, |ui| {
                                    for (value, label) in PRIORITIES {
                                        ui.selectable_value(&mut priority, Some(value), label);
                                    }
                                });
                            if ui.button("Завершить…").clicked() {
                                self.dialog =
                                    Some(Dialog::Terminate(identity, key.pid, name.clone()));
                            }
                        });
                    });
                    if priority != selection.priority
                        && let Some(value) = priority
                    {
                        self.change_priority(identity, key.pid, &name, value);
                    }

                    ui.separator();
                    ui.heading("Потоки, сеть и открытые файлы");
                    ui.horizontal_wrapped(|ui| {
                        let busy = matches!(self.detail_state, DetailState::Loading(_));
                        if ui
                            .add_enabled(!busy, egui::Button::new("Обновить сведения"))
                            .clicked()
                        {
                            self.request_details(identity, ctx);
                        }
                        if ui
                            .add_enabled(
                                !busy && self.elevated,
                                egui::Button::new("Выбрать Handle…"),
                            )
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("Программы", &["exe"])
                                .pick_file()
                        {
                            if path
                                .file_stem()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| {
                                    ["handle", "handle64", "handle64a"]
                                        .iter()
                                        .any(|candidate| name.eq_ignore_ascii_case(candidate))
                                })
                            {
                                self.handle_tool = Some(path);
                                self.request_details(identity, ctx);
                            } else {
                                self.set_status(
                                    "Выбери программу Microsoft Sysinternals Handle",
                                    true,
                                );
                            }
                        }
                    });
                    match &self.detail_state {
                        DetailState::Empty => {
                            ui.label("Нажмите «Обновить сведения».");
                        }
                        DetailState::Loading(_) => {
                            ui.spinner();
                        }
                        DetailState::Ready(Err(error)) => {
                            ui.colored_label(ui.visuals().error_fg_color, format!("{error:#}"));
                        }
                        DetailState::Ready(Ok(details)) => show_details(ui, details),
                    }
                });
            });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut action) = self.dialog.take() else {
            return;
        };
        let mut accepted = false;
        let mut cancelled = false;
        egui::Modal::new(egui::Id::new("action")).show(ctx, |ui| {
            let caption = match &mut action {
                Dialog::Terminate(_, pid, name) => {
                    ui.heading("Завершить процесс?");
                    ui.label(format!("{name} · PID {pid}"));
                    ui.label("Несохранённые данные процесса могут быть потеряны.");
                    "Завершить"
                }
                Dialog::Launch(path, args) => {
                    ui.heading("Запустить программу?");
                    ui.label(path.display().to_string());
                    ui.add(egui::TextEdit::singleline(args).hint_text("Аргументы, если нужны"));
                    if self.elevated {
                        ui.label("Программа будет запущена с правами администратора.");
                    }
                    "Запустить"
                }
            };
            ui.horizontal(|ui| {
                cancelled = ui.button("Отмена").clicked();
                accepted = ui.button(caption).clicked();
            });
        });

        if accepted {
            match action {
                Dialog::Terminate(identity, pid, name) => self.terminate(identity, pid, &name),
                Dialog::Launch(path, args) => match windows::launch(&path, &args) {
                    Ok(pid) => self.set_status(format!("Программа запущена · PID {pid}"), false),
                    Err(error) => self.set_status(format!("{error:#}"), true),
                },
            }
        } else if !cancelled {
            self.dialog = Some(action);
        }
    }
}

impl eframe::App for TaskManager {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.refresh();
        self.receive_details();
        self.toolbar(ctx);
        self.inspector(ctx);
        self.process_list(ctx);
        self.dialogs(ctx);
        let wait = self
            .refreshed
            .map_or(INTERVAL, |last| INTERVAL.saturating_sub(last.elapsed()));
        ctx.request_repaint_after(wait);
    }
}

fn chart(ui: &mut egui::Ui, title: &str, points: &[f32], upper: f32, color: Color32) {
    ui.label(title);
    let (response, painter) =
        ui.allocate_painter(vec2(ui.available_width(), 48.0), egui::Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    painter.hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );
    if points.len() > 1 {
        let points = points
            .iter()
            .enumerate()
            .map(|(index, point)| {
                pos2(
                    rect.left() + index as f32 / (points.len() - 1) as f32 * rect.width(),
                    rect.bottom() - (point / upper).clamp(0.0, 1.0) * rect.height(),
                )
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(2.0_f32, color)));
    }
}

fn show_details(ui: &mut egui::Ui, details: &Details) {
    for (title, items) in [
        ("Потоки", &details.threads),
        ("Сеть TCP и UDP", &details.network),
    ] {
        egui::CollapsingHeader::new(title).show(ui, |ui| match items {
            Ok(rows) if rows.is_empty() => {
                ui.label("Записей нет.");
            }
            Ok(rows) => {
                for row in rows {
                    ui.monospace(row);
                }
            }
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("{error:#}"));
            }
        });
    }
    egui::CollapsingHeader::new("Открытые файлы").show(ui, |ui| match &details.files {
        Some(Ok(text)) if text.trim().is_empty() => { ui.label("Записей нет."); }
        Some(Ok(text)) => { ui.monospace(text); }
        Some(Err(error)) => { ui.colored_label(ui.visuals().error_fg_color, format!("{error:#}")); }
        None => { ui.label("Для просмотра откройте приложение от администратора и выберите Microsoft Sysinternals Handle."); }
    });
}
