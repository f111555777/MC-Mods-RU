use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::game;
use crate::model::{
    format_duration, lang_summary, suggested_pack_name, ModEntry, Progress, ScanReport,
};
use crate::scan::ScanOptions;
use crate::settings::{LibraryMode, ProviderKind, Settings};
use crate::translate::{run_job, Event, Outcome};

const PACK_FORMATS: &[(u32, &str)] = game::PACK_FORMATS;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Id,
    Strings,
    Todo,
    Status,
}

pub struct App {
    settings: Settings,
    mods: Vec<ModEntry>,
    warnings: Vec<String>,
    jars_without_lang: usize,

    scanning: bool,
    job_running: bool,
    cancel: Option<Arc<AtomicBool>>,

    tx: Sender<Event>,
    rx: Receiver<Event>,

    progress: Progress,
    log: Vec<String>,
    outcome: Option<Outcome>,
    error: Option<String>,

    models: Vec<String>,
    hide_without_lang: bool,
    show_log: bool,
    show_key: bool,

    sort_key: SortKey,
    sort_asc: bool,
    show_temp_help: bool,
    show_batch_help: bool,
    pack_path_edited: bool,
    /// Формат версии не переопределять автоопределением.
    auto_format: bool,
    checking: bool,
    scan_generation: u64,
    conflict_warnings: Vec<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let mut settings = Settings::load();
        setup_theme(&cc.egui_ctx, settings.dark_theme);
        let _ = settings.apply_instance_root();
        let (tx, rx) = channel();
        let mut app = Self {
            settings,
            mods: Vec::new(),
            warnings: Vec::new(),
            jars_without_lang: 0,
            scanning: false,
            job_running: false,
            cancel: None,
            tx,
            rx,
            progress: Progress::default(),
            log: Vec::new(),
            outcome: None,
            error: None,
            models: Vec::new(),
            hide_without_lang: true,
            show_log: true,
            show_key: false,
            sort_key: SortKey::Name,
            sort_asc: true,
            show_temp_help: false,
            show_batch_help: false,
            pack_path_edited: false,
            auto_format: true,
            checking: false,
            scan_generation: 0,
            conflict_warnings: Vec::new(),
        };
        if let Some(dir) = app.settings.progress_dir.as_deref() {
            if let Ok(saved) = Progress::load(&dir.join("progress.json")) {
                if saved.done < saved.total {
                    // Возобновления нет: переведённое уже в кэше, файл прогресса — только след.
                    app.push_log(format!(
                        "Прошлый запуск прервался на {} / {}. Запустите перевод снова — готовые строки возьмутся из кэша.",
                        saved.done, saved.total
                    ));
                    let _ = saved.clear();
                }
            }
        }
        if PathBuf::from(&app.settings.mods_dir).is_dir() {
            app.start_scan();
        }
        if let Some(warning) = crate::settings::load_warning() {
            app.error = Some(warning.to_string());
        }
        app
    }

    fn start_scan(&mut self) {
        // Корень сборки применяем только когда папка модов ещё не задана:
        // иначе он затирал бы выбор пользователя при каждом обновлении списка.
        if self.settings.mods_dir.trim().is_empty() {
            if let Err(err) = self.settings.apply_instance_root() {
                self.error = Some(err.to_string());
                return;
            }
        }
        let dir = PathBuf::from(&self.settings.mods_dir);
        if !dir.is_dir() {
            self.error = Some(format!("Папка не найдена: {}", dir.display()));
            return;
        }
        self.error = None;
        self.outcome = None;
        self.scanning = true;
        self.apply_detected_version();
        if let Err(err) = self.settings.save() {
            self.push_log(format!("Не удалось сохранить настройки: {err:#}"));
            self.error = Some(format!("Не удалось сохранить настройки: {err:#}"));
        }
        self.mods.clear();
        self.warnings.clear();
        self.jars_without_lang = 0;
        self.push_log(format!("Сканирую {}", dir.display()));

        let tx = self.tx.clone();
        let opts = ScanOptions {
            reuse_existing: self.settings.reuse_existing,
            skip_non_latin: self.settings.skip_non_latin,
            pack_path: self.settings.pack_path(),
            cache: Some(crate::translate::open_cache(&self.settings)),
            library: crate::library::open_read_for_settings(&self.settings),
            library_mode: self.settings.library_mode,
        };
        self.scan_generation = self.scan_generation.wrapping_add(1);
        let generation = self.scan_generation;
        std::thread::spawn(move || {
            let report = crate::scan::scan(&dir, &opts);
            let _ = tx.send(Event::ScanDoneGeneration(report, generation));
        });
    }

    fn apply_detected_version(&mut self) {
        if !self.auto_format {
            return;
        }
        let Some(game_dir) = game::game_dir(&self.settings.mods_dir) else {
            return;
        };
        let Some(version) = game::detect_version(&game_dir) else {
            self.push_log("Версию игры определить не удалось — выберите вручную".into());
            return;
        };
        match game::pack_format_for(&version) {
            Some(format) => {
                if self.settings.pack_format != format {
                    self.settings.pack_format = format;
                    self.push_log(format!("Версия игры: {version} → pack_format {format}"));
                }
            }
            None => self.push_log(format!(
                "Версия игры {version} неизвестна — выберите формат вручную"
            )),
        }
    }

    fn start_job(&mut self) {
        let selected: Vec<ModEntry> = self
            .mods
            .iter()
            .filter(|m| m.selected && m.has_langs() && m.error.is_none())
            .cloned()
            .collect();
        if selected.is_empty() {
            self.error = Some("Не выбрано ни одного мода с локализацией".into());
            return;
        }
        self.error = None;
        self.outcome = None;
        self.log.clear();
        self.job_running = true;
        self.progress = Progress::default();

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        let tx = self.tx.clone();
        let settings = self.settings.clone();
        std::thread::spawn(move || {
            run_job(settings, selected, tx, cancel);
        });
    }

    fn check_connection(&mut self) {
        let settings = self.settings.clone();
        let tx = self.tx.clone();
        self.push_log(format!("Проверяю {}", settings.base_url()));
        self.checking = true;
        std::thread::spawn(move || match crate::providers::list_models(&settings) {
            Ok(models) => {
                if models.is_empty() {
                    let _ = tx.send(Event::Log("Соединение есть, но список моделей пуст".into()));
                }
                let _ = tx.send(Event::Models(models));
            }
            Err(err) => {
                let _ = tx.send(Event::Log(format!("Ошибка соединения: {err:#}")));
                let _ = tx.send(Event::Models(Vec::new()));
            }
        });
    }

    fn push_log(&mut self, message: String) {
        if self.log.len() > 800 {
            self.log.remove(0);
        }
        self.log.push(message);
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Log(message) => {
                self.push_log(message);
            }
            Event::Progress(progress) => {
                self.progress = progress;
            }
            Event::Done(outcome) => {
                self.job_running = false;
                self.cancel = None;
                self.progress.done = self.progress.total;
                let _ = self.progress.clear();
                self.push_log(format!(
                    "Готово: переведено {}, из библиотеки {}, из кэша {}, ручные правки записаны {} · пропущено {} из {} · осталось английским: {}, нет в ответе: {}, битые маркеры: {}, пусто: {}",
                    outcome.translated,
                    outcome.library_hits,
                    outcome.cached,
                    outcome.manual_back,
                    outcome.skipped,
                    outcome.total,
                    outcome.untranslated,
                    outcome.missing,
                    outcome.broken,
                    outcome.empty
                ));
                self.outcome = Some(outcome);
            }
            Event::Failed(err) => {
                self.job_running = false;
                self.cancel = None;
                self.push_log(format!("Ошибка: {err}"));
                self.error = Some(err);
            }
            Event::Cancelled => {
                self.job_running = false;
                self.cancel = None;
                let _ = self.progress.clear();
                self.push_log("Отменено пользователем".into());
            }
            Event::Models(models) => {
                self.checking = false;
                self.push_log(format!("Доступные модели: {}", models.len()));
                self.models = models;
                // Выбранную модель молча не меняем: смена модели меняет и цену, и качество.
                let current = self.settings.model().to_string();
                if !self.models.is_empty() && !self.models.iter().any(|m| *m == current) {
                    self.push_log(format!(
                        "Модель «{current}» не найдена в списке доступных — выберите другую"
                    ));
                }
            }
            Event::ScanDoneGeneration(report, generation) => {
                if generation == self.scan_generation {
                    self.on_scan_done(report);
                }
            }
        }
    }

    fn on_scan_done(&mut self, report: ScanReport) {
        self.scanning = false;
        self.jars_without_lang = report.jars_without_lang;
        self.warnings = report.warnings.clone();
        let total = report.mods.len();
        let with_lang = report.mods.iter().filter(|m| m.has_langs()).count();
        // Выбор модов переживает обновление списка: сравниваем по имени файла.
        let previous: std::collections::HashMap<String, bool> = self
            .mods
            .iter()
            .map(|m| (m.file_name.clone(), m.selected))
            .collect();
        self.mods = report.mods;
        let library_hits: usize = self.mods.iter().map(|m| m.library_strings).sum();
        let cache_hits: usize = self.mods.iter().map(|m| m.cache_strings).sum();
        self.push_log(format!(
            "Библиотека/кэш уже покрывают {} строк (библиотека: {}, кэш: {})",
            library_hits + cache_hits, library_hits, cache_hits
        ));
        self.conflict_warnings = crate::model::source_conflicts(&self.mods)
            .into_iter()
            .take(10)
            .map(|(namespace, key, first_mod, second_mod)| {
                format!("Конфликт исходника: {namespace}/{key} в «{first_mod}» и «{second_mod}»")
            })
            .collect();
        for m in &mut self.mods {
            if let Some(selected) = previous.get(&m.file_name) {
                m.selected = *selected;
            }
        }
        self.push_log(format!(
            "Найдено модов: {total}, с локализацией: {with_lang}, без локализации: {}",
            self.jars_without_lang
        ));
        for warning in self.warnings.clone() {
            self.push_log(warning);
        }
    }
}

fn setup_theme(ctx: &egui::Context, dark_theme: bool) {
    let mut visuals = if dark_theme {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    if dark_theme {
        visuals.override_text_color = Some(Color32::from_rgb(232, 238, 235));
        visuals.panel_fill = Color32::from_rgb(24, 29, 32);
        visuals.window_fill = Color32::from_rgb(18, 22, 24);
        visuals.faint_bg_color = Color32::from_rgb(31, 37, 40);
        visuals.extreme_bg_color = Color32::from_rgb(13, 16, 18);
        visuals.selection.bg_fill = Color32::from_rgb(47, 91, 84);
        visuals.selection.stroke = egui::Stroke::new(1.0, Color32::from_rgb(82, 177, 161));
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(24, 29, 32);
        visuals.widgets.noninteractive.bg_stroke =
            egui::Stroke::new(1.0, Color32::from_rgb(52, 61, 65));
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(31, 37, 40);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(27, 33, 36);
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(61, 71, 75));
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 58, 57);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(34, 48, 48);
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(82, 177, 161));
        visuals.widgets.active.bg_fill = Color32::from_rgb(38, 145, 132);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(47, 91, 84);
        visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(82, 177, 161));
        visuals.hyperlink_color = Color32::from_rgb(82, 177, 161);
        visuals.warn_fg_color = Color32::from_rgb(226, 193, 111);
        visuals.error_fg_color = Color32::from_rgb(230, 126, 112);
    } else {
        visuals.override_text_color = Some(Color32::from_rgb(35, 43, 50));
        visuals.panel_fill = Color32::from_rgb(247, 249, 251);
        visuals.window_fill = Color32::from_rgb(255, 255, 255);
        visuals.faint_bg_color = Color32::from_rgb(242, 245, 248);
        visuals.extreme_bg_color = Color32::from_rgb(255, 255, 255);
        visuals.selection.bg_fill = Color32::from_rgb(210, 237, 232);
        visuals.selection.stroke = egui::Stroke::new(1.0, Color32::from_rgb(38, 145, 132));
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(255, 255, 255);
        visuals.widgets.noninteractive.bg_stroke =
            egui::Stroke::new(1.0, Color32::from_rgb(224, 229, 234));
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(255, 255, 255);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(247, 249, 251);
        visuals.widgets.inactive.bg_stroke =
            egui::Stroke::new(1.0, Color32::from_rgb(218, 224, 230));
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(238, 247, 245);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(244, 248, 247);
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(38, 145, 132));
        visuals.widgets.active.bg_fill = Color32::from_rgb(38, 145, 132);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(210, 237, 232);
        visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(29, 124, 112));
        visuals.hyperlink_color = Color32::from_rgb(29, 124, 112);
        visuals.warn_fg_color = Color32::from_rgb(177, 124, 35);
        visuals.error_fg_color = Color32::from_rgb(190, 72, 72);
    }

    ctx.set_visuals(visuals);
    ctx.style_mut_of(
        if dark_theme {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        },
        |style| {
            style.spacing.item_spacing = egui::vec2(9.0, 8.0);
            style.spacing.button_padding = egui::vec2(12.0, 8.0);
            style.spacing.indent = 18.0;
            style.spacing.window_margin = egui::Margin::same(12);
            style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
            style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
            style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);
        },
    );
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        "C:/Windows/Fonts/segoeui.ttf",
        "C:/Windows/Fonts/tahoma.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let name = "ui-sans".to_string();
            fonts
                .font_data
                .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, name.clone());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push(name);
            break;
        }
    }
    ctx.set_fonts(fonts);
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.rx.try_recv() {
            self.on_event(event);
        }
        if self.job_running || self.scanning || self.checking {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.header(ui);
        self.settings_panel(ui);
        self.footer(ui);
        self.mods_panel(ui);
    }

    fn on_exit(&mut self) {
        if let Err(err) = self.settings.save() {
            self.push_log(format!("Не удалось сохранить настройки: {err:#}"));
            self.error = Some(format!("Не удалось сохранить настройки: {err:#}"));
        }
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("MC Mods RU");
                ui.label(
                    RichText::new("перевод модов Minecraft на русский")
                        .weak()
                        .small(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .checkbox(&mut self.settings.dark_theme, "Тёмная тема")
                        .changed()
                    {
                        setup_theme(ui.ctx(), self.settings.dark_theme);
                        if let Err(err) = self.settings.save() {
                            self.push_log(format!("Не удалось сохранить настройки: {err:#}"));
                            self.error = Some(format!("Не удалось сохранить настройки: {err:#}"));
                        }
                    }
                    if ui.button("Открыть папку").clicked() {
                        open_in_explorer(&PathBuf::from(&self.settings.mods_dir));
                    }
                    if ui
                        .add_enabled(!self.scanning, egui::Button::new("Обновить список"))
                        .clicked()
                    {
                        self.start_scan();
                    }
                });
            });
            ui.add_space(4.0);
        });
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("settings")
            .resizable(true)
            .default_size(340.0)
            .size_range(egui::Rangef::new(280.0, 460.0))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add_space(4.0);
                    ui.label(RichText::new("Корень сборки").strong());
                    ui.horizontal(|ui| {
                        let field_width = (ui.available_width()
                            - ui.spacing().interact_size.x
                            - ui.spacing().item_spacing.x)
                            .max(0.0);
                        ui.add_sized(
                            [field_width, ui.spacing().interact_size.y],
                            egui::TextEdit::singleline(&mut self.settings.instance_root)
                                .hint_text("папка конкретной сборки Minecraft"),
                        );
                        if ui.button("…").clicked() {
                            if let Some(dir) = rfd::FileDialog::new()
                                .set_title("Корень сборки")
                                .pick_folder()
                            {
                                self.settings.instance_root = dir.to_string_lossy().to_string();
                                if let Err(err) = self.settings.apply_instance_root() {
                                    self.error = Some(err.to_string());
                                } else {
                                    self.error = None;
                                    self.start_scan();
                                }
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(RichText::new("Папка с модами").strong());
                    ui.horizontal(|ui| {
                        let field_width = (ui.available_width()
                            - ui.spacing().interact_size.x
                            - ui.spacing().item_spacing.x)
                            .max(0.0);
                        ui.add_sized(
                            [field_width, ui.spacing().interact_size.y],
                            egui::TextEdit::singleline(&mut self.settings.mods_dir),
                        );
                        if ui.button("…").clicked() {
                            if let Some(dir) =
                                rfd::FileDialog::new().set_title("Папка mods").pick_folder()
                            {
                                self.settings.mods_dir = dir.to_string_lossy().to_string();
                                self.start_scan();
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(RichText::new("Куда класть ресурспак").strong());
                    ui.add_enabled_ui(!self.settings.install_to_game, |ui| {
                        ui.horizontal(|ui| {
                            let field_width = (ui.available_width()
                                - ui.spacing().interact_size.x
                                - ui.spacing().item_spacing.x)
                                .max(0.0);
                            ui.add_sized(
                                [field_width, ui.spacing().interact_size.y],
                                egui::TextEdit::singleline(&mut self.settings.out_dir),
                            );
                            if ui.button("…").clicked() {
                                if let Some(dir) = rfd::FileDialog::new()
                                    .set_title("Папка для ресурспака")
                                    .pick_folder()
                                {
                                    self.settings.out_dir = dir.to_string_lossy().to_string();
                                }
                            }
                        });
                    });
                    ui.checkbox(
                        &mut self.settings.install_to_game,
                        "Писать прямо в папку resourcepacks игры",
                    );
                    ui.checkbox(
                        &mut self.settings.enable_resourcepack,
                        "Включить ресурспак в options.txt (явное подтверждение)",
                    )
                    .on_hover_text("Изменит только запись resourcePacks; после подтверждения и закрытия игры.");
                    if self.settings.install_to_game {
                        ui.label(
                            RichText::new(
                                "Пак запишется в resourcepacks рядом с папкой mods. Если папка игры не определится — в папку из поля выше.",
                            )
                            .small()
                            .weak(),
                        );
                    }

                    ui.separator();
                    ui.label(RichText::new("Переводчик").strong());
                    egui::ComboBox::from_id_salt("provider")
                        .selected_text(self.settings.provider.label())
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            for kind in [ProviderKind::Llama, ProviderKind::OpenAi] {
                                ui.selectable_value(
                                    &mut self.settings.provider,
                                    kind,
                                    kind.label(),
                                );
                            }
                        });

                    match self.settings.provider {
                        ProviderKind::Llama => {
                            ui.add_space(4.0);
                            ui.label("Адрес llama-server");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.llama_url)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("http://127.0.0.1:8080"),
                            );
                            ui.add_space(4.0);
                            ui.label("Модель");
                            self.model_picker(ui, true);
                        }
                        ProviderKind::OpenAi => {
                            ui.add_space(4.0);
                            ui.label("Base URL");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.openai_url)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("https://api.deepseek.com/v1"),
                            );
                            ui.add_space(4.0);
                            ui.label("Модель");
                            self.model_picker(ui, false);
                            ui.add_space(4.0);
                            ui.label("API-ключ");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.settings.openai_key)
                                        .password(!self.show_key)
                                        .desired_width(ui.available_width() - 60.0),
                                );
                                ui.checkbox(&mut self.show_key, "показать");
                            });
                            ui.label(
                                RichText::new("Ключ хранится в config.json открытым текстом")
                                    .small()
                                    .weak(),
                            );
                        }
                    }

                    ui.horizontal(|ui| {
                        if ui.button("Проверить связь").clicked() {
                            self.check_connection();
                        }
                        ui.label(
                            RichText::new(format!("{} моделей", self.models.len()))
                                .small()
                                .weak(),
                        );
                    });

                    ui.separator();
                    ui.label(RichText::new("Параметры").strong());
                    ui.horizontal(|ui| {
                        if ui.link("Температура").on_hover_text("Меньше — точнее, больше — креативнее. Для модов лучше 0.1–0.3.").clicked() {
                            self.show_temp_help = !self.show_temp_help;
                        }
                        ui.add(
                            egui::Slider::new(&mut self.settings.temperature, 0.0..=1.0)
                                .fixed_decimals(2),
                        );
                    });
                    if self.show_temp_help {
                        ui.label(RichText::new("Меньше — точнее, больше — креативнее. Для модов лучше 0.1–0.3.").small().weak());
                    }
                    ui.horizontal(|ui| {
                        if ui.link("Строк в запросе").on_hover_text("Больше — быстрее, но выше риск путаницы строк. Оптимально 10–20.").clicked() {
                            self.show_batch_help = !self.show_batch_help;
                        }
                        ui.add(egui::DragValue::new(&mut self.settings.batch_size).range(1..=80));
                    });
                    if self.show_batch_help {
                        ui.label(RichText::new("Больше — быстрее, но выше риск путаницы строк. Оптимально 10–20.").small().weak());
                    }
                    ui.checkbox(
                        &mut self.settings.reuse_existing,
                        "Использовать готовый перевод из мода",
                    );
                    let had_pack = self.settings.existing_pack;
                    ui.checkbox(
                        &mut self.settings.existing_pack,
                        "Учитывать готовый ресурспак",
                    )
                    .on_hover_text(
                        "Строки, которые уже есть в выбранном zip-паке, не будут переводиться заново.",
                    );
                    if self.settings.existing_pack {
                        let mut rescan = false;
                        ui.horizontal(|ui| {
                            let field_width = (ui.available_width()
                                - ui.spacing().interact_size.x
                                - ui.spacing().item_spacing.x)
                                .max(0.0);
                            let response = ui.add_sized(
                                [field_width, ui.spacing().interact_size.y],
                                egui::TextEdit::singleline(
                                    &mut self.settings.existing_pack_path,
                                )
                                .hint_text("готовый ресурспак .zip"),
                            );
                            if response.changed() {
                                self.pack_path_edited = true;
                            }
                            if response.lost_focus() && self.pack_path_edited {
                                self.pack_path_edited = false;
                                rescan = true;
                            }
                            if ui.button("…").clicked() {
                                let mut dialog = rfd::FileDialog::new()
                                    .set_title("Готовый ресурспак")
                                    .add_filter("Ресурспак", &["zip"]);
                                if let Some(dir) =
                                    game::resourcepacks_dir(&self.settings.mods_dir)
                                {
                                    if dir.is_dir() {
                                        dialog = dialog.set_directory(dir);
                                    }
                                }
                                if let Some(file) = dialog.pick_file() {
                                    self.settings.existing_pack_path =
                                        file.to_string_lossy().to_string();
                                    rescan = true;
                                }
                            }
                        });
                        if rescan {
                            self.start_scan();
                        }
                        ui.label(
                            RichText::new(
                                "Новые переводы дописываются в этот пак — отдельный файл не создаётся.",
                            )
                            .small()
                            .weak(),
                        );
                    }
                    if self.settings.existing_pack != had_pack {
                        self.start_scan();
                    }
                    ui.checkbox(
                        &mut self.settings.skip_non_latin,
                        "Пропускать строки без латиницы",
                    );

                    ui.separator();
                    ui.label(RichText::new("Ресурспак").strong());
                    if self.settings.existing_pack {
                        ui.label(
                            RichText::new(
                                "Переводы дописываются в выбранный zip — имя и версия пака не используются.",
                            )
                            .small()
                            .weak(),
                        );
                    }
                    ui.horizontal(|ui| {
                        ui.label("Имя пака").on_hover_text(
                            "В режиме «авто» имя собирается из названий отмеченных модов и суффикса «(RU)». Для одного мода — «Название (RU)», для нескольких — «Первый + N (RU)». Снимите галочку, чтобы ввести своё.",
                        );
                        ui.checkbox(&mut self.settings.auto_pack_name, "авто");
                    });
                    if self.settings.auto_pack_name {
                        self.settings.pack_name = suggested_pack_name(&self.mods);
                    }
                    ui.add_enabled(
                        !self.settings.auto_pack_name,
                        egui::TextEdit::singleline(&mut self.settings.pack_name)
                            .desired_width(f32::INFINITY)
                            .hint_text("Имя ресурспака"),
                    );
                    ui.horizontal(|ui| {
                        ui.label("Версия игры").on_hover_text(
                            "Версия Minecraft, для которой собирается ресурспак (pack_format в pack.mcmeta).",
                        );
                        let current = PACK_FORMATS
                            .iter()
                            .find(|(v, _)| *v == self.settings.pack_format)
                            .map(|(_, name)| format!("{name} ({})", self.settings.pack_format))
                            .unwrap_or_else(|| format!("{}", self.settings.pack_format));
                        egui::ComboBox::from_id_salt("pack_format")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                for (value, version) in PACK_FORMATS {
                                    if ui
                                        .selectable_value(
                                            &mut self.settings.pack_format,
                                            *value,
                                            format!("{version} — {value}"),
                                        )
                                        .changed()
                                    {
                                        // Ручной выбор версии не должен откатываться автоопределением.
                                        self.auto_format = false;
                                    }
                                }
                            });
                        if !self.auto_format {
                            ui.label(RichText::new("вручную").weak().small());
                        }
                    });

                    ui.separator();
                    ui.label(RichText::new("Глоссарий (необязательно)").strong());
                    ui.horizontal(|ui| {
                        let field_width = (ui.available_width()
                            - ui.spacing().interact_size.x
                            - ui.spacing().item_spacing.x)
                            .max(0.0);
                        ui.add_sized(
                            [field_width, ui.spacing().interact_size.y],
                            egui::TextEdit::singleline(&mut self.settings.glossary_path)
                                .hint_text("термин = перевод"),
                        );
                        if ui.button("…").clicked() {
                            if let Some(file) = rfd::FileDialog::new()
                                .set_title("Файл глоссария")
                                .add_filter("Текст", &["txt", "md"])
                                .pick_file()
                            {
                                self.settings.glossary_path = file.to_string_lossy().to_string();
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(RichText::new("Библиотека переводов").strong());
                    ui.checkbox(
                        &mut self.settings.library_enabled,
                        "Использовать библиотеку переводов",
                    );
                    ui.horizontal(|ui| {
                        let mut mode = self.settings.library_mode;
                        egui::ComboBox::from_id_salt("library_mode")
                            .selected_text(LibraryMode::label(mode))
                            .show_ui(ui, |ui| {
                                for candidate in [LibraryMode::Auto, LibraryMode::Reviewed] {
                                    ui.selectable_value(&mut mode, candidate, LibraryMode::label(candidate));
                                }
                            });
                        if mode != self.settings.library_mode {
                            self.settings.library_mode = mode;
                        }
                    });
                    ui.horizontal(|ui| {
                        let field_width = (ui.available_width()
                            - ui.spacing().interact_size.x
                            - ui.spacing().item_spacing.x)
                            .max(0.0);
                        ui.add_sized(
                            [field_width, ui.spacing().interact_size.y],
                            egui::TextEdit::singleline(&mut self.settings.library_path)
                                .hint_text("путь library.db (пусто = по умолчанию)"),
                        );
                    });
                    ui.label(
                        RichText::new(format!("Файл: {}", crate::library::resolve_path(&self.settings).display()))
                            .small()
                            .weak(),
                    );
                    ui.checkbox(
                        &mut self.settings.library_harvest,
                        "Засевать из ru_ru модов и готового пакета",
                    );
                    ui.checkbox(
                        &mut self.settings.library_migrate_legacy,
                        "Переносить старый translations.json при запуске",
                    );
                    if ui.button("Статистика библиотеки").clicked() {
                        match crate::library::Library::open_read(&crate::library::resolve_path(&self.settings)) {
                            Ok(Some(library)) => match library.stats() {
                                Ok(stats) => self.push_log(format!(
                                    "Библиотека: {} строк ({} global / {} mod, проверенных {}) · {}",
                                    stats.total, stats.global, stats.mod_entries, stats.reviewed,
                                    stats.path.display()
                                )),
                                Err(err) => self.push_log(format!("Не удалось прочитать статистику библиотеки: {err:#}")),
                            },
                            Ok(None) => self.push_log("Библиотека не найдена — она создатся при первом переводе".to_string()),
                            Err(err) => self.push_log(format!("Не удалось открыть библиотеку: {err:#}")),
                        }
                    }

                    ui.add_space(10.0);
                    if ui.button("Сохранить настройки").clicked() {
                        match self.settings.save() {
                            Ok(()) => self.push_log("Настройки сохранены".into()),
                            Err(err) => {
                                let message = format!("Не удалось сохранить настройки: {err:#}");
                                self.push_log(message.clone());
                                self.error = Some(message);
                            }
                        }
                    }
                    ui.add_space(10.0);
                });
            });
    }

    fn model_picker(&mut self, ui: &mut egui::Ui, local: bool) {
        if self.models.is_empty() {
            let current = if local {
                &mut self.settings.llama_model
            } else {
                &mut self.settings.openai_model
            };
            ui.add(
                egui::TextEdit::singleline(current)
                    .desired_width(f32::INFINITY)
                    .hint_text("имя модели"),
            );
            return;
        }
        let models = self.models.clone();
        let current = if local {
            self.settings.llama_model.clone()
        } else {
            self.settings.openai_model.clone()
        };
        egui::ComboBox::from_id_salt(if local { "llama_model" } else { "openai_model" })
            .selected_text(current)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for model in &models {
                    let target = if local {
                        &mut self.settings.llama_model
                    } else {
                        &mut self.settings.openai_model
                    };
                    ui.selectable_value(target, model.clone(), model);
                }
            });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("footer")
            .resizable(true)
            .default_size(if self.show_log { 210.0 } else { 110.0 })
            .size_range(egui::Rangef::new(110.0, 260.0))
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if self.job_running {
                        let fraction = self.progress.fraction();
                        let bar = egui::ProgressBar::new(fraction)
                            .text(format!("{} / {}", self.progress.done, self.progress.total))
                            .animate(true);
                        ui.add_sized([ui.available_width() - 220.0, 22.0], bar);
                        if let Some(eta) = self.progress.eta() {
                            ui.label(format!("~{}", format_duration(eta)));
                        }
                        if ui.button("Отмена").clicked() {
                            if let Some(cancel) = &self.cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                        }
                    } else {
                        let (jars, strings, todo) = lang_summary(&self.mods, true);
                        if ui
                            .add_enabled(
                                !self.scanning && todo > 0,
                                egui::Button::new(format!("Перевести {todo} строк")),
                            )
                            .clicked()
                        {
                            self.start_job();
                        }
                        ui.label(
                            RichText::new(format!(
                                "выбрано: {jars} мод. · {strings} строк · {todo} к переводу"
                            ))
                            .weak(),
                        );
                    }
                });

                if let Some(outcome) = &self.outcome {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Ресурспак: {}", outcome.pack_path.display()))
                                .color(Color32::from_rgb(38, 145, 132)),
                        );
                        if ui.button("Показать в проводнике").clicked() {
                            reveal_in_explorer(&outcome.pack_path);
                        }
                        if ui.button("Скопировать путь").clicked() {
                            ui.ctx()
                                .copy_text(outcome.pack_path.to_string_lossy().to_string());
                        }
                        if let Some(report_path) = &outcome.report_path {
                            if ui.button("Показать отчёт").clicked() {
                                reveal_in_explorer(report_path);
                            }
                        }
                    });
                }
                if let Some(error) = &self.error {
                    ui.label(RichText::new(error).color(Color32::from_rgb(190, 72, 72)));
                }

                if self.job_running && !self.progress.label.is_empty() {
                    ui.label(RichText::new(&self.progress.label).small().weak().italics());
                }

                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.show_log, "Журнал");
                    if !self.log.is_empty() && ui.button("Очистить").clicked() {
                        self.log.clear();
                    }
                });
                if self.show_log {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.log {
                                ui.label(RichText::new(line).monospace().small());
                            }
                        });
                }
            });
    }

    fn mods_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.scanning, egui::Button::new("Выбрать все"))
                    .clicked()
                {
                    for m in &mut self.mods {
                        if m.has_langs() {
                            m.selected = true;
                        }
                    }
                }
                if ui
                    .add_enabled(!self.scanning, egui::Button::new("Снять все"))
                    .clicked()
                {
                    for m in &mut self.mods {
                        m.selected = false;
                    }
                }
                if ui
                    .add_enabled(!self.scanning, egui::Button::new("Только непереведённые"))
                    .clicked()
                {
                    for m in &mut self.mods {
                        m.selected = m.has_langs() && m.todo > 0;
                    }
                }
                ui.checkbox(&mut self.hide_without_lang, "Скрыть без локализации");
                if self.scanning {
                    ui.spinner();
                    ui.label("Сканирую…");
                }
            });
            for conflict in self.conflict_warnings.iter().take(5) {
                ui.colored_label(Color32::from_rgb(255, 180, 90), conflict);
            }
            if self.conflict_warnings.len() > 5 {
                ui.label(format!(
                    "Ещё конфликтов: {}",
                    self.conflict_warnings.len() - 5
                ));
            }
            ui.separator();

            let mut sort_key = self.sort_key;
            let mut sort_asc = self.sort_asc;

            let mut rows: Vec<(usize, &ModEntry)> = self
                .mods
                .iter()
                .enumerate()
                .filter(|(_, m)| !self.hide_without_lang || m.has_langs() || m.error.is_some())
                .collect();
            rows.sort_by(|(_, a), (_, b)| {
                let ord = compare_mods(a, b, sort_key);
                if sort_asc {
                    ord
                } else {
                    ord.reverse()
                }
            });

            if rows.is_empty() {
                ui.add_space(24.0);
                ui.label(
                    RichText::new("Моды не найдены. Укажите папку mods слева.")
                        .weak()
                        .italics(),
                );
                return;
            }

            let mut toggled: Option<(usize, bool)> = None;
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let table_width = ui.available_width().max(620.0);
                    ui.set_min_width(table_width);
                    TableBuilder::new(ui)
                        .striped(true)
                        .resizable(true)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::exact(26.0))
                        .column(Column::initial(320.0).at_least(120.0).clip(true))
                        .column(Column::initial(170.0).at_least(80.0).clip(true))
                        .column(Column::initial(70.0).at_least(50.0))
                        .column(Column::initial(100.0).at_least(70.0))
                        .column(Column::remainder().at_least(90.0).clip(true))
                        .header(22.0, |mut header| {
                            header.col(|ui| {
                                ui.label(RichText::new("✓").strong());
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "Мод",
                                    SortKey::Name,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "ID",
                                    SortKey::Id,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "Строк",
                                    SortKey::Strings,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "К переводу",
                                    SortKey::Todo,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "Статус",
                                    SortKey::Status,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                        })
                        .body(|body| {
                            body.rows(24.0, rows.len(), |mut row| {
                                let (index, m) = rows[row.index()];
                                row.col(|ui| {
                                    let mut checked = m.selected;
                                    ui.add_enabled_ui(m.has_langs() && m.error.is_none(), |ui| {
                                        if ui.checkbox(&mut checked, "").changed() {
                                            toggled = Some((index, checked));
                                        }
                                    });
                                });
                                row.col(|ui| {
                                    ui.add(
                                        egui::Label::new(RichText::new(&m.name).color(
                                            if m.has_langs() {
                                                ui.visuals().text_color()
                                            } else {
                                                ui.visuals().weak_text_color()
                                            },
                                        ))
                                        .truncate(),
                                    );
                                });
                                row.col(|ui| {
                                    ui.label(
                                        RichText::new(if m.mod_id.is_empty() {
                                            "—"
                                        } else {
                                            &m.mod_id
                                        })
                                        .monospace()
                                        .small(),
                                    );
                                });
                                row.col(|ui| {
                                    ui.label(if m.has_langs() {
                                        m.strings.to_string()
                                    } else {
                                        "—".into()
                                    });
                                });
                                row.col(|ui| {
                                    if !m.has_langs() {
                                        ui.label("—");
                                    } else if m.todo == 0 {
                                        ui.label(
                                            RichText::new("переведён")
                                                .color(Color32::from_rgb(38, 145, 132)),
                                        )
                                        .on_hover_text(
                                            "Все строки уже есть в моде или в выбранном ресурспаке",
                                        );
                                    } else {
                                        ui.label(m.todo.to_string())
                                            .on_hover_text("Столько строк ещё нужно перевести");
                                    }
                                });
                                row.col(|ui| {
                                    let color = if m.error.is_some() {
                                        Color32::from_rgb(190, 72, 72)
                                    } else if m.has_langs() && m.todo == 0 {
                                        Color32::from_rgb(38, 145, 132)
                                    } else if m.has_langs() && m.todo == m.strings {
                                        Color32::from_rgb(177, 124, 35)
                                    } else {
                                        ui.visuals().weak_text_color()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(status_key(m)).small().color(color),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                        });
                });
            self.sort_key = sort_key;
            self.sort_asc = sort_asc;
            if let Some((index, value)) = toggled {
                if let Some(m) = self.mods.get_mut(index) {
                    m.selected = value;
                }
            }
        });
    }
}

fn sortable_header(
    ui: &mut egui::Ui,
    title: &str,
    key: SortKey,
    current: &mut SortKey,
    asc: &mut bool,
) {
    let arrow = if *current == key {
        if *asc {
            " ↑"
        } else {
            " ↓"
        }
    } else {
        ""
    };
    let response =
        ui.add(egui::Button::new(RichText::new(format!("{title}{arrow}")).strong()).frame(false));
    if response.clicked() {
        if *current == key {
            *asc = !*asc;
        } else {
            *current = key;
            *asc = true;
        }
    }
    response.on_hover_text("Сортировать по этому столбцу");
}

fn compare_mods(a: &ModEntry, b: &ModEntry, key: SortKey) -> std::cmp::Ordering {
    let primary = match key {
        SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        SortKey::Id => a.mod_id.to_lowercase().cmp(&b.mod_id.to_lowercase()),
        SortKey::Strings => a.strings.cmp(&b.strings),
        SortKey::Todo => a.todo.cmp(&b.todo),
        SortKey::Status => status_key(a)
            .to_lowercase()
            .cmp(&status_key(b).to_lowercase()),
    };
    primary.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
}

fn status_key(m: &ModEntry) -> String {
    if let Some(err) = &m.error {
        format!("ошибка: {err}")
    } else if !m.has_langs() {
        "нет en_us".to_string()
    } else if m.version.is_empty() {
        String::new()
    } else {
        format!("v{}", m.version)
    }
}

fn open_in_explorer(path: &std::path::Path) {
    if path.is_dir() {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
}

fn reveal_in_explorer(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer")
        .arg("/select,")
        .arg(path)
        .spawn();
}
