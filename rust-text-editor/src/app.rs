use std::{
    env,
    ops::Range,
    process::Command,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Color32, FontFamily, FontId, Key, KeyboardShortcut, Modifiers,
    text::{CCursor, CCursorRange},
};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use crate::document::Document;

const EDITOR_ID: &str = "document-editor";
const SEARCH_ID: &str = "search-query";

pub struct Editor {
    document: Document,
    status: String,
    status_is_error: bool,
    show_search: bool,
    show_settings: bool,
    focus_search: bool,
    query: String,
    replacement: String,
    search_from: usize,
    selection: Option<Range<usize>>,
    monospace: bool,
    font_size: f32,
    color: Color32,
    autosave: bool,
    interval: u64,
    last_save: Instant,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            document: Document::default(),
            status: String::new(),
            status_is_error: false,
            show_search: false,
            show_settings: false,
            focus_search: false,
            query: String::new(),
            replacement: String::new(),
            search_from: 0,
            selection: None,
            monospace: false,
            font_size: 17.0,
            color: Color32::from_rgb(232, 234, 239),
            autosave: false,
            interval: 30,
            last_save: Instant::now(),
        }
    }
}

impl Editor {
    fn report(&mut self, text: impl Into<String>, error: bool) {
        self.status = text.into();
        self.status_is_error = error;
    }

    fn new_window(&mut self) {
        // Each OS window has its own document, history and autosave timer.
        if let Err(error) = env::current_exe().and_then(|exe| Command::new(exe).spawn()) {
            self.report(format!("Не удалось открыть окно. {error}"), true);
        }
    }

    fn open(&mut self) {
        let Some(path) = FileDialog::new()
            .add_filter("Текстовые файлы", &["txt"])
            .add_filter("Все файлы", &["*"])
            .pick_file()
        else {
            return;
        };

        if !self.confirm_discard() {
            return;
        }

        match Document::open(path) {
            Ok(document) => {
                self.document = document;
                self.search_from = 0;
                self.selection = Some(0..0);
                self.last_save = Instant::now();
                self.report("Файл открыт", false);
            }
            Err(error) => self.report(format!("Не удалось открыть файл UTF-8. {error}"), true),
        }
    }

    fn save(&mut self, save_as: bool, automatic: bool) -> bool {
        let path = if let Some(path) = self.document.path().filter(|_| !save_as) {
            path.to_path_buf()
        } else {
            let dialog = FileDialog::new().add_filter("Текстовые файлы", &["txt"]);
            let dialog = if let Some(path) = self.document.path() {
                dialog
                    .set_file_name(self.document.name())
                    .set_directory(path.parent().unwrap_or(path))
            } else {
                dialog.set_file_name("document.txt")
            };
            let Some(mut path) = dialog.save_file() else {
                return false;
            };
            if path.extension().is_none() {
                path.set_extension("txt");
                if path.exists()
                    && MessageDialog::new()
                        .set_title("Заменить файл?")
                        .set_description(path.to_string_lossy())
                        .set_buttons(MessageButtons::YesNo)
                        .show()
                        != MessageDialogResult::Yes
                {
                    return false;
                }
            }
            path
        };

        self.last_save = Instant::now();
        match self.document.save(path) {
            Ok(()) => {
                self.report(
                    if automatic {
                        "Файл автосохранён"
                    } else {
                        "Файл сохранён"
                    },
                    false,
                );
                true
            }
            Err(error) => {
                self.report(format!("Не удалось сохранить файл. {error}"), true);
                false
            }
        }
    }

    fn confirm_discard(&mut self) -> bool {
        if !self.document.is_dirty() {
            return true;
        }

        match MessageDialog::new()
            .set_title("Несохранённые изменения")
            .set_description(format!(
                "Сохранить изменения в документе «{}»?",
                self.document.name()
            ))
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::YesNoCancel)
            .show()
        {
            MessageDialogResult::Yes => self.save(false, false),
            MessageDialogResult::No => true,
            _ => false,
        }
    }

    fn tick_autosave(&mut self, ctx: &egui::Context) {
        if !(self.autosave && self.document.is_dirty() && self.document.path().is_some()) {
            return;
        }
        let interval = Duration::from_secs(self.interval);
        if self.last_save.elapsed() >= interval {
            self.save(false, true);
        }
        ctx.request_repaint_after(interval.saturating_sub(self.last_save.elapsed()));
    }

    fn find_next(&mut self) {
        if let Some(found) = self.document.find(&self.query, self.search_from) {
            self.search_from = found.end;
            self.selection = Some(found);
            self.report("Совпадение выделено", false);
        } else {
            self.report("Совпадений нет", false);
        }
    }

    fn replace_all(&mut self) {
        let count = self.document.text.matches(&self.query).count();
        if count > 0 {
            self.document.text = self.document.text.replace(&self.query, &self.replacement);
            self.document.record_edit();
            self.search_from = 0;
        }
        self.report(format!("Заменено совпадений: {count}"), false);
    }

    fn undo(&mut self) {
        self.document.undo();
        self.search_from = 0;
    }

    fn redo(&mut self) {
        self.document.redo();
        self.search_from = 0;
    }

    #[cfg(windows)]
    fn print_current(&mut self, frame: &eframe::Frame) {
        if self.document.text.is_empty() {
            self.report("Документ пуст", false);
            return;
        }

        match crate::print::print(frame, self.document.name(), &self.document.text) {
            Ok(true) => self.report("Документ отправлен на печать", false),
            Ok(false) => {}
            Err(error) => self.report(format!("Не удалось напечатать документ. {error}"), true),
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context, _frame: &eframe::Frame) {
        let take = |modifiers, key| {
            ctx.input_mut(|input| input.consume_shortcut(&KeyboardShortcut::new(modifiers, key)))
        };
        let ctrl = Modifiers::CTRL;
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        #[cfg(windows)]
        if take(ctrl, Key::P) {
            self.print_current(_frame);
        }
        if take(ctrl, Key::N) {
            self.new_window();
        }
        if take(ctrl, Key::O) {
            self.open();
        }
        if take(ctrl_shift, Key::S) {
            self.save(true, false);
        } else if take(ctrl, Key::S) {
            self.save(false, false);
        }
        if take(ctrl, Key::F) || take(ctrl, Key::H) {
            self.show_search = true;
            self.focus_search = true;
        }

        if ctx.memory(|memory| memory.has_focus(egui::Id::new(EDITOR_ID))) {
            if take(ctrl_shift, Key::Z) || take(ctrl, Key::Y) {
                self.redo();
            } else if take(ctrl, Key::Z) {
                self.undo();
            }
        }
    }

    fn toolbar(&mut self, ctx: &egui::Context, _frame: &eframe::Frame) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Новое окно").on_hover_text("Ctrl+N").clicked() {
                    self.new_window();
                }
                if ui.button("Открыть…").on_hover_text("Ctrl+O").clicked() {
                    self.open();
                }
                if ui.button("Сохранить").on_hover_text("Ctrl+S").clicked() {
                    self.save(false, false);
                }
                if ui
                    .button("Сохранить как…")
                    .on_hover_text("Ctrl+Shift+S")
                    .clicked()
                {
                    self.save(true, false);
                }

                #[cfg(windows)]
                if ui.button("Печать…").on_hover_text("Ctrl+P").clicked() {
                    self.print_current(_frame);
                }

                ui.separator();

                if ui
                    .add_enabled(self.document.can_undo(), egui::Button::new("Отменить"))
                    .on_disabled_hover_text("История пуста")
                    .on_hover_text("Ctrl+Z")
                    .clicked()
                {
                    self.undo();
                    ui.memory_mut(|memory| memory.request_focus(egui::Id::new(EDITOR_ID)));
                }
                if ui
                    .add_enabled(self.document.can_redo(), egui::Button::new("Повторить"))
                    .on_hover_text("Ctrl+Y")
                    .clicked()
                {
                    self.redo();
                    ui.memory_mut(|memory| memory.request_focus(egui::Id::new(EDITOR_ID)));
                }
                if ui
                    .toggle_value(&mut self.show_search, "Поиск и замена")
                    .changed()
                {
                    self.focus_search = self.show_search;
                }

                ui.toggle_value(&mut self.show_settings, "Настройки");
            });
        });
    }

    fn settings_panel(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }

        egui::SidePanel::right("editor_settings")
            .resizable(false)
            .default_width(260.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label("Шрифт редактора");
                    ui.radio_value(&mut self.monospace, false, "Пропорциональный");
                    ui.radio_value(&mut self.monospace, true, "Моноширинный");
                    ui.add(egui::Slider::new(&mut self.font_size, 12.0..=32.0).text("Размер"));

                    ui.separator();
                    ui.label("Цвет текста");
                    egui::color_picker::color_picker_color32(
                        ui,
                        &mut self.color,
                        egui::color_picker::Alpha::Opaque,
                    );

                    ui.separator();
                    let changed = ui
                        .checkbox(&mut self.autosave, "Автосохранение")
                        .on_hover_text("Для файлов, у которых уже есть имя на диске")
                        .changed();
                    let interval_changed = ui
                        .add_enabled(
                            self.autosave,
                            egui::Slider::new(&mut self.interval, 5..=300).suffix(" с"),
                        )
                        .changed();
                    if changed || interval_changed {
                        self.last_save = Instant::now();
                    }
                });
            });
    }

    fn search_panel(&mut self, ctx: &egui::Context) {
        if !self.show_search {
            return;
        }
        egui::TopBottomPanel::top("search").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Найти");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .id(egui::Id::new(SEARCH_ID))
                        .desired_width(140.0),
                );
                if std::mem::take(&mut self.focus_search) {
                    field.request_focus();
                }
                if field.changed() {
                    self.search_from = 0;
                }
                let enter = field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
                if ui
                    .add_enabled(!self.query.is_empty(), egui::Button::new("Следующее"))
                    .clicked()
                    || (enter && !self.query.is_empty())
                {
                    self.find_next();
                }

                ui.label("Заменить на");
                ui.add(egui::TextEdit::singleline(&mut self.replacement).desired_width(140.0));
                if ui
                    .add_enabled(!self.query.is_empty(), egui::Button::new("Заменить всё"))
                    .clicked()
                {
                    self.replace_all();
                }
            });
        });
    }

    fn edit_text(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let font = FontId::new(
                        self.font_size,
                        if self.monospace {
                            FontFamily::Monospace
                        } else {
                            FontFamily::Proportional
                        },
                    );
                    let rows = (ui.available_height() / (self.font_size * 1.4)).max(1.0) as usize;
                    let mut output = egui::TextEdit::multiline(&mut self.document.text)
                        .id(egui::Id::new(EDITOR_ID))
                        .font(font)
                        .text_color(self.color)
                        .desired_width(f32::INFINITY)
                        .desired_rows(rows)
                        .show(ui);

                    if output.response.changed() {
                        self.document.record_edit();
                        self.search_from = 0;
                    }
                    if let Some(selection) = self.selection.take() {
                        let cursor =
                            |index| CCursor::new(self.document.text[..index].chars().count());
                        let start = cursor(selection.start);
                        let end = cursor(selection.end);
                        output
                            .state
                            .cursor
                            .set_char_range(Some(CCursorRange::two(start, end)));
                        output.state.store(ctx, output.response.id);
                        output.response.request_focus();
                        let rect = output
                            .galley
                            .pos_from_cursor(&output.galley.from_ccursor(start));
                        ui.scroll_to_rect(
                            rect.translate(output.galley_pos.to_vec2()),
                            Some(Align::Center),
                        );
                    }
                });
        });
    }
}

impl eframe::App for Editor {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|input| input.viewport().close_requested()) && !self.confirm_discard() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }

        self.shortcuts(ctx, _frame);
        self.toolbar(ctx, _frame);
        self.search_panel(ctx);

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                let name = ui.label(self.document.name());
                if let Some(path) = self.document.path() {
                    name.on_hover_text(path.display().to_string());
                }
                if self.document.is_dirty() {
                    ui.label("Есть несохранённые изменения");
                }
                if self.autosave && self.document.path().is_none() {
                    ui.label("Автосохранение после первого сохранения");
                }
                if !self.status.is_empty() {
                    ui.separator();
                    let color = if self.status_is_error {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.colored_label(color, &self.status);
                }
            });
        });

        self.settings_panel(ctx);
        self.edit_text(ctx);
        self.tick_autosave(ctx);
        let dirty = if self.document.is_dirty() { " *" } else { "" };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "{}{} — Текстовый редактор",
            self.document.name(),
            dirty
        )));
    }
}
