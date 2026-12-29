use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::game;
use crate::model::{
    LogLevel, LogLine, ModEntry, Phase, Progress, ScanReport, SourceConflict, books_summary,
    format_duration, lang_summary, quests_summary, suggested_pack_name,
};
use crate::scan::ScanOptions;
use crate::settings::{LibraryMode, ProviderKind, Settings};
use crate::translate::{Event, Outcome, run_job};

const PACK_FORMATS: &[(u32, &str)] = game::PACK_FORMATS;
/// Сколько последних батчей хранить для спарклайна скорости.
const SPEED_HISTORY: usize = 32;
const LOG_ROW_HEIGHT: f32 = 19.0;
const MAX_LOG_LINES: usize = 800;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Id,
    Strings,
    Todo,
    /// Книги целиком (переведено/всего).
    BooksDone,
    /// Страницы книг.
    Books,
    /// Квесты FTB Quests (переведено/всего ключей).
    Quests,
    Status,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogFilter {
    All,
    Important,
    Model,
    Errors,
}

struct LogEntry {
    time: (u32, u32, u32),
    level: LogLevel,
    message: String,
}

struct Toast {
    level: LogLevel,
    text: String,
    created: Instant,
    ttl: Duration,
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
    log: Vec<LogEntry>,
    log_filter: LogFilter,
    log_query: String,
    log_follow: bool,
    outcome: Option<Outcome>,
    error: Option<String>,

    speed_history: Vec<f32>,
    speed_last_done: usize,
    speed_last_at: Option<Instant>,
    prev_recovered: usize,
    prev_lost: usize,
    toasts: Vec<Toast>,

    models: Vec<String>,
    hide_without_lang: bool,
    show_log: bool,
    show_key: bool,

    sort_key: SortKey,
    sort_asc: bool,
    pack_path_edited: bool,
    checking: bool,
    scan_generation: u64,
    conflicts: Vec<SourceConflict>,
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
            log_filter: LogFilter::All,
            log_query: String::new(),
            log_follow: true,
            outcome: None,
            error: None,
            speed_history: Vec::new(),
            speed_last_done: 0,
            speed_last_at: None,
            prev_recovered: 0,
            prev_lost: 0,
            toasts: Vec::new(),
            models: Vec::new(),
            hide_without_lang: true,
            show_log: true,
            show_key: false,
            sort_key: SortKey::Name,
            sort_asc: true,
            pack_path_edited: false,
            checking: false,
            scan_generation: 0,
            conflicts: Vec::new(),
        };
        if let Some(dir) = app.settings.progress_dir.as_deref() {
            if let Ok(saved) = Progress::load(&dir.join("progress.json")) {
                if saved.done < saved.total {
                    // Возобновления нет: переведённое уже в кэше, файл прогресса — только след.
                    app.push_log_level(
                        LogLevel::Warn,
                        format!(
                            "Прошлый запуск прервался на {} / {}. Запустите перевод снова — готовые строки возьмутся из кэша.",
                            saved.done, saved.total
                        ),
                    );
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
            self.push_log_level(
                LogLevel::Error,
                format!("Не удалось сохранить настройки: {err:#}"),
            );
            self.error = Some(format!("Не удалось сохранить настройки: {err:#}"));
        }
        self.mods.clear();
        self.warnings.clear();
        self.conflicts.clear();
        self.jars_without_lang = 0;
        self.push_log(format!("Сканирую {}", dir.display()));

        let tx = self.tx.clone();
        let mut opts = ScanOptions {
            reuse_existing: self.settings.reuse_existing,
            skip_non_latin: self.settings.skip_non_latin,
            books: self.settings.books,
            quests: self.settings.quests,
            quests_dir: self.settings.quests_dir(),
            pack_path: self.settings.pack_path(),
            cache: Some(crate::translate::open_cache(&self.settings)),
            library: crate::library::open_read_for_settings(&self.settings),
            library_mode: self.settings.library_mode,
        };
        self.scan_generation = self.scan_generation.wrapping_add(1);
        let generation = self.scan_generation;
        std::thread::spawn(move || {
            let report = crate::scan::scan(&dir, &mut opts);
            let _ = tx.send(Event::ScanDoneGeneration(report, generation));
        });
    }

    fn apply_detected_version(&mut self) {
        if !self.settings.auto_format {
            return;
        }
        let Some(game_dir) = game::game_dir(&self.settings.mods_dir) else {
            return;
        };
        let Some(version) = game::detect_version(&game_dir) else {
            self.push_log_level(
                LogLevel::Warn,
                "Версию игры определить не удалось — выберите вручную",
            );
            return;
        };
        match game::pack_format_for(&version) {
            Some(format) => {
                if self.settings.pack_format != format {
                    self.settings.pack_format = format;
                    self.push_log(format!("Версия игры: {version} → pack_format {format}"));
                }
            }
            None => self.push_log_level(
                LogLevel::Warn,
                format!("Версия игры {version} неизвестна — выберите формат вручную"),
            ),
        }
    }

    fn start_job(&mut self) {
        let selected: Vec<ModEntry> = self
            .mods
            .iter()
            .filter(|m| m.selected && m.has_content() && m.error.is_none())
            .cloned()
            .collect();
        if selected.is_empty() {
            self.error = Some(
                "Не выбрано ни одного мода с локализацией, книгами Patchouli или квестами FTB Quests"
                    .into(),
            );
            return;
        }
        self.error = None;
        self.outcome = None;
        self.log.clear();
        self.job_running = true;
        self.progress = Progress::default();
        self.speed_history.clear();
        self.speed_last_done = 0;
        self.speed_last_at = Some(Instant::now());
        self.prev_recovered = 0;
        self.prev_lost = 0;
        self.toasts.clear();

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
                    let _ = tx.send(Event::Log(LogLine::new(
                        LogLevel::Warn,
                        "Соединение есть, но список моделей пуст",
                    )));
                }
                let _ = tx.send(Event::Models(models));
            }
            Err(err) => {
                let _ = tx.send(Event::Log(LogLine::new(
                    LogLevel::Error,
                    format!("Ошибка соединения: {err:#}"),
                )));
                let _ = tx.send(Event::Models(Vec::new()));
            }
        });
    }

    fn push_log(&mut self, message: impl Into<String>) {
        self.push_log_level(LogLevel::Info, message);
    }

    fn push_log_level(&mut self, level: LogLevel, message: impl Into<String>) {
        self.push_log_entry(level, message.into());
    }

    fn push_log_entry(&mut self, level: LogLevel, message: String) {
        if self.log.len() >= MAX_LOG_LINES {
            self.log.remove(0);
        }
        self.log.push(LogEntry {
            time: local_hms(),
            level,
            message: message.clone(),
        });
        if level == LogLevel::Error {
            let brief: String = message.chars().take(160).collect();
            let text = if message.chars().count() > 160 {
                format!("{brief}…")
            } else {
                brief
            };
            self.push_toast(LogLevel::Error, text, Duration::from_secs(7));
        }
    }

    fn push_toast(&mut self, level: LogLevel, text: impl Into<String>, ttl: Duration) {
        if self.toasts.len() >= 4 {
            self.toasts.remove(0);
        }
        self.toasts.push(Toast {
            level,
            text: text.into(),
            created: Instant::now(),
            ttl,
        });
    }

    /// Копит скорость по батчам для спарклайна и показывает тосты о дозапросах/потерях.
    fn track_progress(&mut self, progress: &Progress) {
        let now = Instant::now();
        if progress.done > self.speed_last_done {
            if let Some(last_at) = self.speed_last_at {
                let secs = now.saturating_duration_since(last_at).as_secs_f32();
                if secs > 0.05 {
                    let rate = (progress.done - self.speed_last_done) as f32 / secs;
                    if rate.is_finite() && rate > 0.0 {
                        if self.speed_history.len() >= SPEED_HISTORY {
                            self.speed_history.remove(0);
                        }
                        self.speed_history.push(rate);
                    }
                }
            }
            self.speed_last_done = progress.done;
            self.speed_last_at = Some(now);
        }
        if progress.recovered > self.prev_recovered {
            let delta = progress.recovered - self.prev_recovered;
            self.push_toast(
                LogLevel::Ok,
                format!(
                    "Дозапрос: добрано {delta} {} — батч {}/{}",
                    plural_lines(delta),
                    progress.batch_index,
                    progress.batch_total
                ),
                Duration::from_secs(4),
            );
        }
        self.prev_recovered = progress.recovered;
        if progress.lost > self.prev_lost {
            let delta = progress.lost - self.prev_lost;
            self.push_toast(
                LogLevel::Warn,
                format!(
                    "Без перевода: {delta} {} — подробности в журнале",
                    plural_lines(delta)
                ),
                Duration::from_secs(5),
            );
        }
        self.prev_lost = progress.lost;
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Log(line) => {
                self.push_log_entry(line.level, line.message);
            }
            Event::Progress(progress) => {
                self.track_progress(&progress);
                self.progress = progress;
            }
            Event::Done(outcome) => {
                self.job_running = false;
                self.cancel = None;
                self.progress.done = self.progress.total;
                self.progress.phase = Phase::Idle;
                let _ = self.progress.clear();
                let elapsed = self
                    .progress
                    .started
                    .map(|started| started.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                let has_books =
                    outcome.book_pages > 0 || outcome.book_strings > 0 || outcome.book_misses > 0;
                let has_quests =
                    outcome.quest_keys > 0 || outcome.quest_strings > 0 || outcome.quest_misses > 0;
                let books_only = outcome.total == 0 && has_books && !has_quests;
                let quests_only = outcome.total == 0 && has_quests && !has_books;
                let books_note = if has_books {
                    let misses = if outcome.book_misses > 0 {
                        format!(" · без перевода {} строк", outcome.book_misses)
                    } else {
                        String::new()
                    };
                    format!(
                        " · книги: {} стр., {} {}{misses}",
                        outcome.book_pages,
                        outcome.book_strings,
                        plural_lines(outcome.book_strings),
                    )
                } else {
                    String::new()
                };
                let quests_note = if has_quests {
                    let misses = if outcome.quest_misses > 0 {
                        format!(" · без перевода {}", outcome.quest_misses)
                    } else {
                        String::new()
                    };
                    format!(
                        " · квесты: {} ключей, {} {}{misses}",
                        outcome.quest_keys,
                        outcome.quest_strings,
                        plural_lines(outcome.quest_strings),
                    )
                } else {
                    String::new()
                };
                let notes = format!("{books_note}{quests_note}");
                let elapsed_part = if elapsed > 0.0 {
                    format!(" · {}", format_duration(elapsed))
                } else {
                    String::new()
                };
                if books_only {
                    let line = format!(
                        "Готово: книги Patchouli — {} стр., {} {}{}",
                        outcome.book_pages,
                        outcome.book_strings,
                        plural_lines(outcome.book_strings),
                        elapsed_part
                    );
                    self.push_log_entry(LogLevel::Ok, line.clone());
                    self.push_toast(LogLevel::Ok, line, Duration::from_secs(6));
                } else if quests_only {
                    let line = format!(
                        "Готово: квесты FTB Quests — {} ключей, {} {}{}",
                        outcome.quest_keys,
                        outcome.quest_strings,
                        plural_lines(outcome.quest_strings),
                        elapsed_part
                    );
                    self.push_log_entry(LogLevel::Ok, line.clone());
                    self.push_toast(LogLevel::Ok, line, Duration::from_secs(6));
                } else {
                    self.push_log_entry(
                        LogLevel::Ok,
                        format!(
                            "Готово: переведено {}, из библиотеки {}, из кэша {}, ручные правки записаны {} · пропущено {} из {} · осталось английским: {}, нет в ответе: {}, битые маркеры: {}, обрыв перевода: {}, пусто: {}{}",
                            outcome.translated,
                            outcome.library_hits,
                            outcome.cached,
                            outcome.manual_back,
                            outcome.skipped,
                            outcome.total,
                            outcome.untranslated,
                            outcome.missing,
                            outcome.broken,
                            outcome.truncated,
                            outcome.empty,
                            notes
                        ),
                    );
                    let lost = outcome.untranslated
                        + outcome.missing
                        + outcome.broken
                        + outcome.truncated
                        + outcome.empty;
                    let text = if elapsed > 0.0 {
                        format!(
                            "Готово: переведено {} из {} · {} · без перевода {}{}",
                            outcome.translated,
                            outcome.total,
                            format_duration(elapsed),
                            lost,
                            notes
                        )
                    } else {
                        format!(
                            "Готово: переведено {} из {} · без перевода {}{}",
                            outcome.translated, outcome.total, lost, notes
                        )
                    };
                    self.push_toast(LogLevel::Ok, text, Duration::from_secs(6));
                }
                // Пишем путь к ресурспаку только для пакетов, созданных приложением:
                // обычная сборка или новый zip на основе готового пака с другим именем.
                // Готовый пак пользователя, обновлённый на месте, не запоминаем,
                // чтобы следующий запуск в обычном режиме не удалил чужой zip.
                let updated_existing_in_place = self.settings.existing_pack
                    && self.settings.pack_path().as_deref() == Some(outcome.pack_path.as_path());
                if !updated_existing_in_place {
                    self.settings.last_pack_path = Some(outcome.pack_path.clone());
                }
                self.outcome = Some(outcome);
            }
            Event::Failed(err) => {
                self.job_running = false;
                self.cancel = None;
                self.progress.phase = Phase::Idle;
                self.push_log_entry(LogLevel::Error, format!("Ошибка: {err}"));
                self.error = Some(err);
            }
            Event::Cancelled => {
                self.job_running = false;
                self.cancel = None;
                self.progress.phase = Phase::Idle;
                let _ = self.progress.clear();
                self.push_log_entry(LogLevel::Warn, "Отменено пользователем".to_string());
                self.push_toast(
                    LogLevel::Warn,
                    "Отмена: прогресс сохранён в кэше",
                    Duration::from_secs(4),
                );
            }
            Event::Models(models) => {
                self.checking = false;
                self.push_log(format!("Доступные модели: {}", models.len()));
                self.models = models;
                // Выбранную модель молча не меняем: смена модели меняет и цену, и качество.
                let current = self.settings.model().to_string();
                if !self.models.is_empty() && !self.models.iter().any(|m| *m == current) {
                    self.push_log_level(
                        LogLevel::Warn,
                        format!(
                            "Модель «{current}» не найдена в списке доступных — выберите другую"
                        ),
                    );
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
        let total = report.mods.iter().filter(|m| !m.is_quests).count();
        let with_lang = report.mods.iter().filter(|m| m.has_langs()).count();
        let with_books = report.mods.iter().filter(|m| m.book_total > 0).count();
        let with_quests = report.mods.iter().filter(|m| m.is_quests).count();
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
            library_hits + cache_hits,
            library_hits,
            cache_hits
        ));
        for m in &mut self.mods {
            if let Some(selected) = previous.get(&m.file_name) {
                m.selected = *selected;
            }
        }
        self.refresh_conflicts();
        self.push_log(format!(
            "Найдено модов: {total}, с локализацией: {with_lang}, с книгами: {with_books}, с квестами: {with_quests}, без en_us, книг и квестов: {}",
            self.jars_without_lang
        ));
        for warning in self.warnings.clone() {
            self.push_log_level(LogLevel::Warn, warning);
        }
        let (_, _, todo) = lang_summary(&self.mods, true);
        let books = books_summary(&self.mods, true);
        if books.books > 0 {
            let mut line = format!(
                "Книги Patchouli: переведено {}/{} (осталось {}) · страниц {}/{}, строк {} · к переводу {} стр.",
                books.books_done,
                books.books,
                books.books_todo(),
                books.pages_done,
                books.pages,
                books.strings,
                books.pages_todo
            );
            if books.pages_write > 0 {
                line.push_str(&format!(
                    " · записать в ресурспак {} стр.",
                    books.pages_write
                ));
            }
            self.push_log(line);
        }
        let quests = quests_summary(&self.mods, true);
        if quests.keys > 0 {
            let mut line = format!(
                "Квесты FTB Quests: переведено {}/{} ключей (осталось {}) · строк {} · к переводу {}",
                quests.keys_done,
                quests.keys,
                quests.keys.saturating_sub(quests.keys_done),
                quests.strings,
                quests.strings_todo
            );
            if quests.keys_write > 0 {
                line.push_str(&format!(" · записать ключей {}", quests.keys_write));
            }
            self.push_log(line);
        }
        let quests_part = if quests.keys > 0 {
            format!(" · квесты {}/{}", quests.keys_done, quests.keys)
        } else {
            String::new()
        };
        let toast_text = if books.books > 0 {
            format!(
                "Список обновлён: {total} модов · к переводу {todo} {} · книги {}/{}{}{quests_part}",
                plural_lines(todo),
                books.books_done,
                books.books,
                if books.pages_todo > 0 {
                    format!(" (к переводу {} стр.)", books.pages_todo)
                } else {
                    String::new()
                }
            )
        } else {
            format!(
                "Список обновлён: {total} модов · к переводу {todo} {}{quests_part}",
                plural_lines(todo)
            )
        };
        self.push_toast(LogLevel::Info, toast_text, Duration::from_secs(3));
    }

    /// Пересчитывает конфликты исходников по текущему выбору модов.
    fn refresh_conflicts(&mut self) {
        self.conflicts = crate::model::source_conflicts(&self.mods);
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
        self.toasts
            .retain(|toast| toast.created.elapsed() < toast.ttl);
        let mut got_event = false;
        while let Ok(event) = self.rx.try_recv() {
            self.on_event(event);
            got_event = true;
        }
        if got_event {
            // События из рабочего потока показываем сразу, не дожидаясь тика таймера.
            ctx.request_repaint();
        }
        if self.job_running || self.scanning || self.checking || !self.toasts.is_empty() {
            let delay = if self.job_running {
                Duration::from_millis(80)
            } else if !self.toasts.is_empty() {
                Duration::from_millis(100)
            } else {
                Duration::from_millis(150)
            };
            ctx.request_repaint_after(delay);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.header(ui);
        self.settings_panel(ui);
        self.footer(ui);
        self.mods_panel(ui);
        let ctx = ui.ctx().clone();
        self.toasts_ui(&ctx);
    }

    fn on_exit(&mut self) {
        if let Err(err) = self.settings.save() {
            self.push_log_level(
                LogLevel::Error,
                format!("Не удалось сохранить настройки: {err:#}"),
            );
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
                            self.push_log_level(
                                LogLevel::Error,
                                format!("Не удалось сохранить настройки: {err:#}"),
                            );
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
                            let mut dialog = rfd::FileDialog::new().set_title("Папка mods");
                            if let Some(dir) = picker_start_dir(
                                &self.settings.instance_root,
                                &self.settings.mods_dir,
                            ) {
                                dialog = dialog.set_directory(dir);
                            }
                            if let Some(dir) = dialog.pick_folder() {
                                self.settings.mods_dir = dir.to_string_lossy().to_string();
                                self.start_scan();
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(RichText::new("Куда класть ресурспак").strong());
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
                            let mut dialog =
                                rfd::FileDialog::new().set_title("Папка для ресурспака");
                            if let Some(dir) = picker_start_dir(
                                &self.settings.instance_root,
                                &self.settings.out_dir,
                            ) {
                                dialog = dialog.set_directory(dir);
                            }
                            if let Some(dir) = dialog.pick_folder() {
                                self.settings.out_dir = dir.to_string_lossy().to_string();
                            }
                        }
                    });
                    ui.checkbox(
                        &mut self.settings.enable_resourcepack,
                        "Сразу включить ресурспак",
                    )
                    .on_hover_text("Допишет пак в options.txt игры, если выбранная папка — resourcepacks этой сборки. Игра должна быть закрыта.");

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
                        if !self.models.is_empty() {
                            ui.label(
                                RichText::new(format!("{} моделей", self.models.len()))
                                    .small()
                                    .weak(),
                            );
                        }
                    });

                    ui.separator();
                    ui.label(RichText::new("Параметры").strong());
                    ui.horizontal(|ui| {
                        ui.label("Температура").on_hover_text(
                            "Меньше — точнее, больше — креативнее. Для модов лучше 0.1–0.3.",
                        );
                        ui.add(
                            egui::Slider::new(&mut self.settings.temperature, 0.0..=1.0)
                                .fixed_decimals(2),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Строк в запросе").on_hover_text(
                            "Сколько строк отправлять модели в одном запросе (1–80). Лимит символов растёт вместе с настройкой (~210 символов на строку), поэтому длинные тексты больше не режут батч до 20 строк. Больше — быстрее, но выше риск путаницы строк; оптимально 10–20.",
                        );
                        ui.add(egui::DragValue::new(&mut self.settings.batch_size).range(1..=80))
                            .on_hover_text(
                                "Кликните, чтобы ввести число с клавиатуры, или потяните мышью. Значение применяется к следующему запуску перевода.",
                            );
                    });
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
                            sync_pack_name_to_existing(&mut self.settings);
                            self.start_scan();
                        }
                        ui.label(
                            RichText::new(
                                "Пока «Имя пака» совпадает с именем выбранного zip (при выборе файла оно подставляется автоматически), новые переводы дописываются в этот же пак. Если изменить «Имя пака», будет создан новый zip в папке вывода на основе выбранного, а исходный файл останется нетронутым.",
                            )
                            .small()
                            .weak(),
                        );
                    }
                    if self.settings.existing_pack != had_pack {
                        if self.settings.existing_pack {
                            sync_pack_name_to_existing(&mut self.settings);
                        }
                        self.start_scan();
                    }
                    ui.checkbox(
                        &mut self.settings.skip_non_latin,
                        "Пропускать строки без латиницы",
                    );
                    let had_books = self.settings.books;
                    ui.checkbox(&mut self.settings.books, "Переводить книги Patchouli")
                        .on_hover_text(
                            "Ищет страницы en_us в книгах Patchouli и кладёт переводы ru_ru в тот же ресурспак. Учитывает готовые ru_ru в jar и в выбранном паке, кэш и lang-ключи (i18n-книги); шаблоны и книги с use_resource_pack: false пропускаются.",
                        );
                    if self.settings.books != had_books {
                        self.start_scan();
                    }
                    let had_quests = self.settings.quests;
                    ui.checkbox(&mut self.settings.quests, "Переводить квесты FTB Quests")
                        .on_hover_text(
                            "Ищет config/ftbquests/quests в корне сборки. Для 1.21+ пишет lang/ru_ru.snbt (и обновляет испорченные значения в split-файлах lang/ru_ru/); для 1.20.1 правит главы на месте с резервной копией .mcmod-ru.bak. Цветовые коды и маркеры ({image:...}, {@pagebreak}) сохраняются.",
                        );
                    if self.settings.quests != had_quests {
                        self.start_scan();
                    }

                    ui.separator();
                    ui.label(RichText::new("Ресурспак").strong());
                    ui.horizontal(|ui| {
                        ui.label("Имя пака").on_hover_text(
                            "Имя итогового zip-файла в папке вывода. В режиме «авто» оно собирается из названий отмеченных модов + «(RU)»; снимите галочку, чтобы ввести своё. При включённом «Учитывать готовый ресурспак» совпадение имени с выбранным zip дописывает перевод в него, а другое имя создаёт новый пак на его основе.",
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
                            "Определяется по папке сборки; можно выбрать вручную.",
                        );
                        let current = PACK_FORMATS
                            .iter()
                            .find(|(v, _)| *v == self.settings.pack_format)
                            .map(|(_, name)| *name)
                            .unwrap_or("");
                        egui::ComboBox::from_id_salt("pack_format")
                            .selected_text(if current.is_empty() {
                                format!("pack_format {}", self.settings.pack_format)
                            } else {
                                current.to_string()
                            })
                            .show_ui(ui, |ui| {
                                for (value, version) in PACK_FORMATS {
                                    if ui
                                        .selectable_value(
                                            &mut self.settings.pack_format,
                                            *value,
                                            *version,
                                        )
                                        .changed()
                                    {
                                        // Ручной выбор версии не должен откатываться автоопределением.
                                        self.settings.auto_format = false;
                                    }
                                }
                            });
                    });

                    ui.separator();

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
                                .hint_text("путь library.db"),
                        )
                        .on_hover_text(format!(
                            "Файл библиотеки: {}",
                            crate::library::resolve_path(&self.settings).display()
                        ));
                    });
                    ui.checkbox(
                        &mut self.settings.library_harvest,
                        "Пополнять из ru_ru модов и готового пака",
                    )
                    .on_hover_text("Засевать библиотеку готовыми переводами из модов и выбранного ресурспака.");
                    ui.checkbox(
                        &mut self.settings.library_migrate_legacy,
                        "Переносить старый кэш",
                    )
                    .on_hover_text("Одноразово перенести старый translations.json в библиотеку при запуске.");
                    if ui.button("Статистика библиотеки").clicked() {
                        match crate::library::Library::open_read(&crate::library::resolve_path(&self.settings)) {
                            Ok(Some(library)) => match library.stats() {
                                Ok(stats) => self.push_log(format!(
                                    "Библиотека: {} строк ({} global / {} mod, проверенных {}) · {}",
                                    stats.total, stats.global, stats.mod_entries, stats.reviewed,
                                    stats.path.display()
                                )),
                                Err(err) => self.push_log_level(
                                    LogLevel::Error,
                                    format!("Не удалось прочитать статистику библиотеки: {err:#}"),
                                ),
                            },
                            Ok(None) => self.push_log("Библиотека не найдена — она создастся при первом переводе".to_string()),
                            Err(err) => self.push_log_level(
                                LogLevel::Error,
                                format!("Не удалось открыть библиотеку: {err:#}"),
                            ),
                        }
                    }

                    ui.add_space(10.0);
                    if ui.button("Сохранить настройки").clicked() {
                        match self.settings.save() {
                            Ok(()) => self.push_log_level(LogLevel::Ok, "Настройки сохранены"),
                            Err(err) => {
                                let message = format!("Не удалось сохранить настройки: {err:#}");
                                self.push_log_level(LogLevel::Error, message.clone());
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
            .default_size(if self.show_log { 300.0 } else { 150.0 })
            .size_range(egui::Rangef::new(140.0, 560.0))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if self.job_running {
                        let fraction = self.progress.fraction();
                        let smooth = ui.ctx().animate_value_with_time(
                            egui::Id::unique("progress_smooth"),
                            fraction,
                            0.35,
                        );
                        let bar = egui::ProgressBar::new(smooth)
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
                        let (_, strings, todo) = lang_summary(&self.mods, true);
                        let selected_mods = self
                            .mods
                            .iter()
                            .filter(|m| {
                                m.selected && m.has_content() && m.error.is_none() && !m.is_quests
                            })
                            .count();
                        let books = books_summary(&self.mods, true);
                        let quests = quests_summary(&self.mods, true);
                        // Страницы из кэша переводить не нужно, но записать их в пак нужно.
                        let book_write = books.pages_write;
                        let has_work = todo > 0 || book_write > 0 || quests.has_work();
                        let mut parts: Vec<String> = Vec::new();
                        if todo > 0 {
                            parts.push(format!("{todo} строк"));
                        }
                        if book_write > 0 {
                            parts.push(format!("{book_write} стр. книг"));
                        }
                        if quests.strings_todo > 0 {
                            parts.push(format!("{} квест. строк", quests.strings_todo));
                        } else if quests.keys_write > 0 {
                            parts.push(format!("{} кл. квестов", quests.keys_write));
                        }
                        let only_write =
                            todo == 0 && books.pages_todo == 0 && quests.strings_todo == 0;
                        let button_text = if parts.is_empty() {
                            "Перевести".to_string()
                        } else if only_write {
                            format!("Записать {}", parts.join(" и "))
                        } else {
                            format!("Перевести {}", parts.join(" и "))
                        };
                        if ui
                            .add_enabled(
                                !self.scanning && has_work,
                                egui::Button::new(button_text),
                            )
                            .clicked()
                        {
                            self.start_job();
                        }
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "выбрано: {selected_mods} мод. · {strings} строк · {todo} к переводу"
                                ))
                                .weak(),
                            );
                            if books.books > 0 {
                                let mut line = format!(
                                    "Книги: {}/{} переведено",
                                    books.books_done, books.books
                                );
                                if books.pages > 0 {
                                    line.push_str(&format!(
                                        " · страниц {}/{}, к переводу {} стр.",
                                        books.pages_done, books.pages, books.pages_todo
                                    ));
                                    if books.pages_write > 0 {
                                        line.push_str(&format!(
                                            " · записать в пак {} стр.",
                                            books.pages_write
                                        ));
                                    }
                                }
                                ui.label(RichText::new(line).small().weak());
                            }
                            if quests.keys > 0 {
                                let mut line = format!(
                                    "Квесты: {}/{} ключей переведено · строк {}, к переводу {}",
                                    quests.keys_done,
                                    quests.keys,
                                    quests.strings,
                                    quests.strings_todo
                                );
                                if quests.keys_write > 0 {
                                    line.push_str(&format!(
                                        " · записать ключей {}",
                                        quests.keys_write
                                    ));
                                }
                                ui.label(RichText::new(line).small().weak());
                            }
                        });
                    }
                });

                if self.job_running {
                    self.status_pulse(ui);
                    self.stats_row(ui);
                }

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

                self.log_toolbar(ui);
                if self.show_log {
                    self.log_panel(ui);
                }
            });
    }

    /// Живая строка статуса: что прямо сейчас делает программа/модель и сколько это длится.
    fn status_pulse(&self, ui: &mut egui::Ui) {
        let p = &self.progress;
        let dark = ui.visuals().dark_mode;
        let accent = accent_color(dark);
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(14.0));
            let phase_secs = p
                .phase_started
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0);
            let mut parts: Vec<String> = Vec::new();
            match p.phase {
                Phase::Idle | Phase::Prepare => {
                    parts.push("Подготовка: читаю кэш и библиотеку…".into())
                }
                Phase::Books => {
                    if p.batch_index > 0 {
                        parts.push(format!(
                            "Книга {}/{} · {} {}",
                            p.batch_index,
                            p.batch_total.max(p.batch_index),
                            p.batch_size,
                            plural_lines(p.batch_size)
                        ));
                    } else {
                        parts.push("Книги: читаю страницы…".into());
                    }
                }
                Phase::Quests => {
                    if p.batch_index > 0 {
                        parts.push(format!(
                            "Квесты FTB Quests: батч {}/{} · {} {}",
                            p.batch_index,
                            p.batch_total.max(p.batch_index),
                            p.batch_size,
                            plural_lines(p.batch_size)
                        ));
                    } else {
                        parts.push("Квесты: читаю файлы…".into());
                    }
                }
                Phase::Build => parts.push("Сборка ресурспака…".into()),
                _ => {
                    if p.batch_index > 0 {
                        parts.push(format!(
                            "Батч {}/{} · {} {}",
                            p.batch_index,
                            p.batch_total,
                            p.batch_size,
                            plural_lines(p.batch_size)
                        ));
                    }
                    let detail = match p.phase {
                        Phase::Request => format!("запрос к модели {:.1} с", phase_secs),
                        Phase::RetryWait => {
                            let left = p
                                .phase_deadline
                                .map(|d| d.saturating_duration_since(Instant::now()).as_secs_f64())
                                .unwrap_or(0.0);
                            format!("повтор через {:.0} с", left.ceil())
                        }
                        Phase::Verify => format!("проверка ответа {:.1} с", phase_secs),
                        Phase::Recover => format!("дозапрос недостающих строк {:.1} с", phase_secs),
                        Phase::Save => format!("запись результата {:.1} с", phase_secs),
                        _ => String::new(),
                    };
                    parts.push(detail);
                    if p.phase == Phase::Request && p.max_attempts > 1 {
                        parts.push(format!("попытка {}/{}", p.attempt.max(1), p.max_attempts));
                    }
                    if !p.model.is_empty() {
                        parts.push(p.model.clone());
                    }
                }
            }
            ui.label(RichText::new(parts.join(" · ")).strong().color(accent));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.speed_history.is_empty() {
                    let avg =
                        self.speed_history.iter().sum::<f32>() / self.speed_history.len() as f32;
                    ui.label(
                        RichText::new(format!("{avg:.1} стр/с"))
                            .small()
                            .color(accent),
                    );
                    sparkline(ui, &self.speed_history, dark);
                }
            });
        });
        if !p.label.trim().is_empty()
            && !matches!(p.phase, Phase::Idle | Phase::Prepare | Phase::Build)
        {
            ui.label(
                RichText::new(format!("сейчас: «{}»", p.label))
                    .small()
                    .weak(),
            );
        }
    }

    /// Конвейер этапов текущего батча и живые счётчики.
    fn stats_row(&self, ui: &mut egui::Ui) {
        let p = &self.progress;
        if p.phase == Phase::Books {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Книги Patchouli: перевод страниц")
                        .small()
                        .weak(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "страница {} из {} · строк на странице {}",
                            p.batch_index,
                            p.batch_total.max(p.batch_index),
                            p.batch_size
                        ))
                        .small()
                        .weak(),
                    );
                });
            });
            return;
        }
        if p.phase == Phase::Quests {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Квесты FTB Quests: перевод").small().weak());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("ключей {} из {}", p.done, p.total))
                            .small()
                            .weak(),
                    );
                });
            });
            return;
        }
        let dark = ui.visuals().dark_mode;
        let accent = accent_color(dark);
        ui.horizontal(|ui| {
            let active = match p.phase {
                Phase::Request | Phase::RetryWait => 0,
                Phase::Verify => 1,
                Phase::Recover => 2,
                Phase::Save => 3,
                _ => usize::MAX,
            };
            if active != usize::MAX {
                let steps = ["Модель", "Проверка", "Дозапрос", "Запись"];
                for (index, name) in steps.iter().enumerate() {
                    let (mark, color) = if index < active {
                        ("✓", accent)
                    } else if index == active {
                        ("●", accent)
                    } else {
                        ("·", ui.visuals().weak_text_color())
                    };
                    let text = RichText::new(format!("{mark} {name}")).small();
                    let text = if index == active {
                        text.strong().color(color)
                    } else if index < active {
                        text.color(color)
                    } else {
                        text.weak()
                    };
                    ui.label(text);
                    if index + 1 < steps.len() {
                        ui.label(RichText::new("→").small().weak());
                    }
                }
            } else {
                ui.label(
                    RichText::new("этапы: Модель → Проверка → Дозапрос → Запись")
                        .small()
                        .weak(),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut counters: Vec<String> = Vec::new();
                counters.push(format!("модель {}", p.translated_now));
                if p.cache_hits > 0 {
                    counters.push(format!("кэш {}", p.cache_hits));
                }
                if p.library_hits > 0 {
                    counters.push(format!("библ. {}", p.library_hits));
                }
                if p.skipped > 0 {
                    counters.push(format!("пропущено {}", p.skipped));
                }
                if p.retries > 0 {
                    let mut text = format!("дозапросы {}", p.retries);
                    if p.recovered > 0 {
                        text.push_str(&format!(" (+{})", p.recovered));
                    }
                    counters.push(text);
                }
                if p.lost > 0 {
                    counters.push(format!("без перевода {}", p.lost));
                }
                ui.label(RichText::new(counters.join(" · ")).small().weak());
            });
        });
    }

    fn log_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.show_log, "Журнал");
            if !self.show_log {
                return;
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.log_query)
                    .hint_text("поиск по журналу")
                    .desired_width(130.0),
            );
            for (filter, label) in [
                (LogFilter::All, "Всё"),
                (LogFilter::Important, "Важно"),
                (LogFilter::Model, "Модель"),
                (LogFilter::Errors, "Ошибки"),
            ] {
                let response = ui.selectable_label(self.log_filter == filter, label);
                let response = if filter == LogFilter::Important {
                    response.on_hover_text(
                        "Жёлтые строки («ВАЖНО») — предупреждения: перевод продолжается, но что-то стоит проверить (например, конфликты исходников, пропуски или ошибки запросов).",
                    )
                } else {
                    response
                };
                if response.clicked() {
                    self.log_filter = filter;
                }
            }
            ui.checkbox(&mut self.log_follow, "Автопрокрутка");
            let indices = self.filtered_log_indices();
            if ui
                .add_enabled(!indices.is_empty(), egui::Button::new("Скопировать"))
                .on_hover_text("Скопировать видимые строки журнала в буфер обмена")
                .clicked()
            {
                let text = self.visible_log_text(&indices);
                let count = indices.len();
                ui.ctx().copy_text(text);
                self.push_toast(
                    LogLevel::Ok,
                    format!("Журнал скопирован: {count} {}", plural_lines(count)),
                    Duration::from_secs(3),
                );
            }
            if ui.button("Очистить").clicked() {
                self.log.clear();
            }
            ui.label(
                RichText::new(format!("{}/{}", indices.len(), self.log.len()))
                    .small()
                    .weak(),
            );
        });
    }

    fn log_panel(&mut self, ui: &mut egui::Ui) {
        let indices = self.filtered_log_indices();
        if indices.is_empty() {
            ui.add_space(4.0);
            let hint = if self.log.is_empty() {
                "Журнал пуст"
            } else {
                "Нет строк под выбранный фильтр"
            };
            ui.label(RichText::new(hint).small().weak());
            return;
        }
        let dark = ui.visuals().dark_mode;
        let follow = self.log_follow;
        let log = &self.log;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("log_scroll")
                .auto_shrink([false, false])
                .stick_to_bottom(follow)
                .show_rows(ui, LOG_ROW_HEIGHT, indices.len(), |ui, range| {
                    for row in range {
                        draw_log_row(ui, &log[indices[row]], dark);
                    }
                });
        });
    }

    fn filtered_log_indices(&self) -> Vec<usize> {
        let query = self.log_query.trim().to_lowercase();
        self.log
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                let level_ok = match self.log_filter {
                    LogFilter::All => true,
                    LogFilter::Important => {
                        matches!(entry.level, LogLevel::Warn | LogLevel::Error)
                    }
                    LogFilter::Model => entry.level == LogLevel::Model,
                    LogFilter::Errors => entry.level == LogLevel::Error,
                };
                level_ok && (query.is_empty() || entry.message.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn visible_log_text(&self, indices: &[usize]) -> String {
        let mut out = String::new();
        for &index in indices {
            let entry = &self.log[index];
            out.push_str(&format!(
                "[{:02}:{:02}:{:02}] {:6} {}\n",
                entry.time.0,
                entry.time.1,
                entry.time.2,
                level_badge(entry.level),
                entry.message
            ));
        }
        out
    }

    /// Всплывающие уведомления в правом верхнем углу.
    fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let dark = ctx.theme() == egui::Theme::Dark;
        egui::Area::new(egui::Id::unique("mcmod_toasts"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-14.0, 54.0))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                for toast in &self.toasts {
                    let elapsed = toast.created.elapsed().as_secs_f32();
                    let ttl = toast.ttl.as_secs_f32().max(0.1);
                    let fade = ((ttl - elapsed) / 0.45)
                        .clamp(0.0, 1.0)
                        .min((elapsed / 0.12).clamp(0.0, 1.0));
                    if fade <= 0.0 {
                        continue;
                    }
                    let style = level_style(toast.level, dark);
                    let fill = if dark {
                        Color32::from_rgb(20, 26, 29)
                    } else {
                        Color32::from_rgb(255, 255, 255)
                    }
                    .gamma_multiply(fade);
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0, style.badge_fg.gamma_multiply(fade)))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(420.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("●").color(style.badge_fg.gamma_multiply(fade)),
                                );
                                ui.label(
                                    RichText::new(&toast.text)
                                        .small()
                                        .color(style.message.gamma_multiply(fade)),
                                );
                            });
                        });
                }
            });
    }

    fn mods_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            let mut selection_changed = false;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.scanning, egui::Button::new("Выбрать все"))
                    .clicked()
                {
                    for m in &mut self.mods {
                        if m.has_content() {
                            m.selected = true;
                        }
                    }
                    selection_changed = true;
                }
                if ui
                    .add_enabled(!self.scanning, egui::Button::new("Снять все"))
                    .clicked()
                {
                    for m in &mut self.mods {
                        m.selected = false;
                    }
                    selection_changed = true;
                }
                if ui
                    .add_enabled(!self.scanning, egui::Button::new("Только непереведённые"))
                    .clicked()
                {
                    for m in &mut self.mods {
                        m.selected = m.has_content()
                            && (m.needs_work() || m.book_done < m.book_total);
                    }
                    selection_changed = true;
                }
                ui.checkbox(
                    &mut self.hide_without_lang,
                    "Скрыть без локализации/книг/квестов",
                );
                if self.scanning {
                    ui.spinner();
                    ui.label("Сканирую…");
                }
            });
            if selection_changed {
                self.refresh_conflicts();
            }
            if !self.conflicts.is_empty() {
                let count = self.conflicts.len();
                ui.colored_label(
                    Color32::from_rgb(255, 180, 90),
                    format!(
                        "Конфликтов исходника: {count} — один и тот же ключ (namespace/key) в разных выбранных модах имеет разный английский текст. В пак попадёт перевод мода, который идёт позже по списку."
                    ),
                )
                .on_hover_text(CONFLICT_HELP);
                for conflict in self.conflicts.iter().take(5) {
                    let mut variants: Vec<String> = conflict
                        .variants
                        .iter()
                        .map(|(mod_name, source)| format!("«{mod_name}»: {}", brief_text(source, 42)))
                        .collect();
                    if variants.len() > 3 {
                        let extra = variants.len() - 3;
                        variants.truncate(3);
                        variants.push(format!("ещё {extra}"));
                    }
                    ui.colored_label(
                        Color32::from_rgb(255, 180, 90),
                        format!(
                            "   {}/{}: {} → в паке победит «{}»",
                            conflict.namespace,
                            conflict.key,
                            variants.join(" ↔ "),
                            conflict.winner_mod
                        ),
                    )
                    .on_hover_text(conflict_hover(conflict));
                }
                if count > 5 {
                    ui.label(format!(
                        "Ещё конфликтов: {} (показаны первые 5; полный список — в --dry-run)",
                        count - 5
                    ));
                }
            }
            ui.separator();

            let mut sort_key = self.sort_key;
            let mut sort_asc = self.sort_asc;

            let mut rows: Vec<(usize, &ModEntry)> = self
                .mods
                .iter()
                .enumerate()
                .filter(|(_, m)| !self.hide_without_lang || m.has_content() || m.error.is_some())
                .collect();
            rows.sort_by(|(_, a), (_, b)| {
                let ord = compare_mods(a, b, sort_key);
                if sort_asc { ord } else { ord.reverse() }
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
                    let table_width = ui.available_width().max(720.0);
                    ui.set_min_width(table_width);
                    TableBuilder::new(ui)
                        .striped(true)
                        .resizable(true)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::exact(26.0))
                        .column(Column::initial(280.0).at_least(120.0).clip(true))
                        .column(Column::initial(150.0).at_least(80.0).clip(true))
                        .column(Column::initial(70.0).at_least(50.0))
                        .column(Column::initial(90.0).at_least(70.0))
                        .column(Column::initial(84.0).at_least(64.0))
                        .column(Column::initial(84.0).at_least(64.0))
                        .column(Column::initial(84.0).at_least(64.0))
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
                                    "Книги",
                                    SortKey::BooksDone,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "Стр. книг",
                                    SortKey::Books,
                                    &mut sort_key,
                                    &mut sort_asc,
                                );
                            });
                            header.col(|ui| {
                                sortable_header(
                                    ui,
                                    "Квесты",
                                    SortKey::Quests,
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
                                    ui.add_enabled_ui(m.has_content() && m.error.is_none(), |ui| {
                                        if ui.checkbox(&mut checked, "").changed() {
                                            toggled = Some((index, checked));
                                        }
                                    });
                                });
                                row.col(|ui| {
                                    ui.add(
                                        egui::Label::new(RichText::new(&m.name).color(
                                            if m.has_content() {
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
                                    if m.is_quests {
                                        ui.label(m.quest_strings.to_string())
                                            .on_hover_text("Переводимых строк в квестах");
                                    } else {
                                        ui.label(if m.has_langs() {
                                            m.strings.to_string()
                                        } else {
                                            "—".into()
                                        });
                                    }
                                });
                                row.col(|ui| {
                                    if m.is_quests {
                                        if m.quest_strings_todo == 0 {
                                            if m.quest_keys_write > 0 {
                                                ui.label("0").on_hover_text(
                                                    "Строки переведены (или в кэше); осталось записать ключи — смотрите столбец «Квесты»",
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new("переведён")
                                                        .color(Color32::from_rgb(38, 145, 132)),
                                                )
                                                .on_hover_text(
                                                    "Все строки квестов уже переведены",
                                                );
                                            }
                                        } else {
                                            ui.label(m.quest_strings_todo.to_string())
                                                .on_hover_text(
                                                    "Столько строк квестов ещё нужно перевести",
                                                );
                                        }
                                    } else if !m.has_langs() {
                                        ui.label("—");
                                    } else if m.todo == 0 {
                                        if m.book_todo > 0 || m.books_todo() > 0 {
                                            ui.label("0").on_hover_text(
                                                "Строки интерфейса переведены; остались книги — смотрите столбцы «Книги» и «Стр. книг»",
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new("переведён")
                                                    .color(Color32::from_rgb(38, 145, 132)),
                                            )
                                            .on_hover_text(
                                                "Все строки уже есть в моде или в выбранном ресурспаке",
                                            );
                                        }
                                    } else {
                                        ui.label(m.todo.to_string())
                                            .on_hover_text("Столько строк ещё нужно перевести");
                                    }
                                });
                                row.col(|ui| {
                                    if m.book_total == 0 {
                                        ui.label("—");
                                    } else {
                                        let done = m.book_done;
                                        let total = m.book_total;
                                        let todo = m.books_todo();
                                        let color = if todo == 0 {
                                            Color32::from_rgb(38, 145, 132)
                                        } else if done == 0 {
                                            Color32::from_rgb(177, 124, 35)
                                        } else {
                                            ui.visuals().weak_text_color()
                                        };
                                        let text = if todo == 0 {
                                            format!("{done}/{total} ✓")
                                        } else {
                                            format!("{done}/{total}")
                                        };
                                        let hover = format!(
                                            "Книг Patchouli: переведено {done} из {total} · осталось {todo} · страниц {}/{}\nЦвет: жёлтый — ещё ни одной переведённой книги, серый — переведено частично, зелёный — всё готово.",
                                            m.book_pages_done, m.book_pages
                                        );
                                        ui.label(RichText::new(text).color(color))
                                            .on_hover_text(hover);
                                    }
                                });
                                row.col(|ui| {
                                    if m.book_pages == 0 {
                                        ui.label("—");
                                    } else if m.book_todo == 0 {
                                        ui.label(
                                            RichText::new(format!("{} ✓", m.book_pages))
                                                .color(Color32::from_rgb(38, 145, 132)),
                                        )
                                        .on_hover_text(format!(
                                            "Страниц книг: {} · строк: {}",
                                            m.book_pages, m.book_strings
                                        ));
                                    } else {
                                        let text = if m.book_todo == m.book_pages {
                                            m.book_pages.to_string()
                                        } else {
                                            format!("{}/{}", m.book_pages - m.book_todo, m.book_pages)
                                        };
                                        ui.label(text).on_hover_text(format!(
                                            "Страниц книг: {} · готово {} · строк: {} · к переводу: {} · записать в пак: {}",
                                            m.book_pages,
                                            m.book_pages_done,
                                            m.book_strings,
                                            m.book_todo,
                                            m.book_pages_write
                                        ));
                                    }
                                });
                                row.col(|ui| {
                                    if !m.is_quests || m.quest_keys == 0 {
                                        ui.label("—");
                                    } else {
                                        let done = m.quest_keys_done;
                                        let total = m.quest_keys;
                                        let todo = total.saturating_sub(done);
                                        let color = if !m.has_quest_work() {
                                            Color32::from_rgb(38, 145, 132)
                                        } else if done == 0 {
                                            Color32::from_rgb(177, 124, 35)
                                        } else {
                                            ui.visuals().weak_text_color()
                                        };
                                        let text = if !m.has_quest_work() {
                                            format!("{done}/{total} ✓")
                                        } else {
                                            format!("{done}/{total}")
                                        };
                                        let mode = if m.quest_legacy {
                                            "1.20.1, главы на месте"
                                        } else {
                                            "1.21+, lang/ru_ru.snbt"
                                        };
                                        let hover = format!(
                                            "Квесты FTB Quests ({mode}): ключей переведено {done} из {total} · осталось {todo} · строк {} · к переводу {} · записать ключей {}\nЦвет: жёлтый — ещё не переведено ни одного ключа, серый — переведено частично, зелёный — всё готово.",
                                            m.quest_strings, m.quest_strings_todo, m.quest_keys_write
                                        );
                                        ui.label(RichText::new(text).color(color))
                                            .on_hover_text(hover);
                                    }
                                });
                                row.col(|ui| {
                                    let color = if m.error.is_some() {
                                        Color32::from_rgb(190, 72, 72)
                                    } else if m.has_content()
                                        && m.todo == 0
                                        && m.book_done == m.book_total
                                        && m.book_pages_write == 0
                                        && !m.has_quest_work()
                                    {
                                        Color32::from_rgb(38, 145, 132)
                                    } else if (m.has_langs() && m.todo == m.strings)
                                        || (!m.has_langs()
                                            && (m.book_total > 0
                                                || m.book_pages > 0
                                                || (m.is_quests && m.quest_keys_done == 0)))
                                    {
                                        Color32::from_rgb(177, 124, 35)
                                    } else {
                                        ui.visuals().weak_text_color()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(status_key(m)).small().color(color),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(
                                        "Цвет статуса: жёлтый — у мода ещё ничего не переведено, серый — переведено частично, зелёный — всё переведено, красный — ошибка.",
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
                self.refresh_conflicts();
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
        if *asc { " ↑" } else { " ↓" }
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
        SortKey::Strings => a.display_strings().cmp(&b.display_strings()),
        SortKey::Todo => a.display_todo().cmp(&b.display_todo()),
        SortKey::BooksDone => a
            .books_todo()
            .cmp(&b.books_todo())
            .then(a.book_total.cmp(&b.book_total)),
        SortKey::Books => a.book_pages.cmp(&b.book_pages),
        SortKey::Quests => a
            .quest_keys
            .saturating_sub(a.quest_keys_done)
            .cmp(&b.quest_keys.saturating_sub(b.quest_keys_done))
            .then(a.quest_keys.cmp(&b.quest_keys)),
        SortKey::Status => status_key(a)
            .to_lowercase()
            .cmp(&status_key(b).to_lowercase()),
    };
    primary.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
}

fn status_key(m: &ModEntry) -> String {
    if let Some(err) = &m.error {
        format!("ошибка: {err}")
    } else if !m.has_content() {
        "нет en_us/книг/квестов".to_string()
    } else if m.is_quests {
        if m.quest_keys == 0 {
            "квесты: нет текста".to_string()
        } else if !m.has_quest_work() {
            format!("квесты: {}/{} ✓", m.quest_keys_done, m.quest_keys)
        } else if m.quest_strings_todo == 0 {
            format!(
                "квесты: {}/{} · записать {} кл.",
                m.quest_keys_done, m.quest_keys, m.quest_keys_write
            )
        } else {
            format!(
                "квесты: {}/{} · к переводу {} стр.",
                m.quest_keys_done, m.quest_keys, m.quest_strings_todo
            )
        }
    } else if m.version.is_empty() {
        String::new()
    } else {
        format!("v{}", m.version)
    }
}

/// При выборе готового ресурспака подставляет имя его файла в «Имя пака»
/// и выключает «авто», чтобы по умолчанию перевод дописывался в этот же пак.
/// Если пользователь затем изменит имя — будет создан новый zip на основе пака.
fn sync_pack_name_to_existing(settings: &mut Settings) {
    let raw = settings.existing_pack_path.trim();
    if raw.is_empty() {
        return;
    }
    let path = std::path::Path::new(raw);
    let Some(stem) = path.file_stem() else {
        return;
    };
    let stem = stem.to_string_lossy().trim().to_string();
    if stem.is_empty() {
        return;
    }
    settings.pack_name = stem;
    settings.auto_pack_name = false;
}

const CONFLICT_HELP: &str = "Что это: один и тот же ключ локализации (namespace/key) есть в нескольких выбранных модах, но английский текст в них разный. В ресурспаке для ключа может храниться только один перевод, поэтому побеждает вариант мода, который идёт позже в списке (при слиянии namespace он перезаписывает остальные).\n\nПочему так: моды нередко дублируют общие ключи (например, в одном namespace) — часто это копипаста с мелкими правками, и тогда конфликт безвреден.\n\nЧто делать: обычно ничего — в игре будет перевод победителя. Если перевод победителя не подходит другому моду, оставьте выбранным только нужный мод и пересоберите пак в обычном режиме (без «Учитывать готовый ресурспак») — тогда в паке будет его вариант.";

fn brief_text(text: &str, max_chars: usize) -> String {
    let single_line: String = text
        .chars()
        .map(|c| if matches!(c, '\n' | '\r') { ' ' } else { c })
        .collect();
    if single_line.chars().count() <= max_chars {
        single_line
    } else {
        let mut cut: String = single_line.chars().take(max_chars).collect();
        cut.push('…');
        cut
    }
}

fn conflict_hover(conflict: &SourceConflict) -> String {
    let mut text = format!("{CONFLICT_HELP}\n\nВарианты:\n");
    for (mod_name, source) in &conflict.variants {
        text.push_str(&format!("• «{mod_name}»: {source:?}\n"));
    }
    text.push_str(&format!("Победит: «{}»", conflict.winner_mod));
    text
}

/// Стартовая папка для диалога выбора: корень сборки, если он задан,
/// иначе текущее значение поля, если папка существует.
fn picker_start_dir(instance_root: &str, current: &str) -> Option<PathBuf> {
    let root = instance_root.trim();
    if !root.is_empty() {
        let path = PathBuf::from(root);
        if path.is_dir() {
            return Some(path);
        }
    }
    let current = current.trim();
    if !current.is_empty() {
        let path = PathBuf::from(current);
        if path.is_dir() {
            return Some(path);
        }
    }
    None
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

fn accent_color(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(110, 205, 188)
    } else {
        Color32::from_rgb(22, 112, 100)
    }
}

fn plural_lines(n: usize) -> &'static str {
    if n % 10 == 1 && n % 100 != 11 {
        "строка"
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        "строки"
    } else {
        "строк"
    }
}

#[derive(Clone, Copy)]
struct LevelStyle {
    time: Color32,
    badge_fg: Color32,
    badge_bg: Color32,
    message: Color32,
}

fn level_badge(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Info => "ИНФО",
        LogLevel::Ok => "ОК",
        LogLevel::Model => "МОДЕЛЬ",
        LogLevel::Warn => "ВАЖНО",
        LogLevel::Error => "ОШИБКА",
    }
}

fn level_style(level: LogLevel, dark: bool) -> LevelStyle {
    if dark {
        let time = Color32::from_rgb(108, 122, 126);
        match level {
            LogLevel::Info => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(160, 176, 179),
                badge_bg: Color32::from_rgba_unmultiplied(110, 130, 135, 40),
                message: Color32::from_rgb(212, 222, 220),
            },
            LogLevel::Ok => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(112, 212, 192),
                badge_bg: Color32::from_rgba_unmultiplied(38, 145, 132, 64),
                message: Color32::from_rgb(194, 232, 224),
            },
            LogLevel::Model => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(142, 182, 246),
                badge_bg: Color32::from_rgba_unmultiplied(70, 115, 195, 62),
                message: Color32::from_rgb(208, 224, 248),
            },
            LogLevel::Warn => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(240, 205, 125),
                badge_bg: Color32::from_rgba_unmultiplied(177, 124, 35, 66),
                message: Color32::from_rgb(238, 222, 178),
            },
            LogLevel::Error => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(250, 152, 140),
                badge_bg: Color32::from_rgba_unmultiplied(190, 72, 72, 74),
                message: Color32::from_rgb(250, 196, 188),
            },
        }
    } else {
        let time = Color32::from_rgb(128, 138, 148);
        match level {
            LogLevel::Info => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(95, 108, 118),
                badge_bg: Color32::from_rgba_unmultiplied(100, 115, 128, 28),
                message: Color32::from_rgb(45, 54, 62),
            },
            LogLevel::Ok => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(22, 112, 100),
                badge_bg: Color32::from_rgba_unmultiplied(38, 145, 132, 34),
                message: Color32::from_rgb(22, 98, 88),
            },
            LogLevel::Model => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(46, 86, 160),
                badge_bg: Color32::from_rgba_unmultiplied(60, 105, 190, 30),
                message: Color32::from_rgb(38, 75, 140),
            },
            LogLevel::Warn => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(150, 98, 16),
                badge_bg: Color32::from_rgba_unmultiplied(190, 135, 35, 42),
                message: Color32::from_rgb(132, 88, 14),
            },
            LogLevel::Error => LevelStyle {
                time,
                badge_fg: Color32::from_rgb(175, 48, 48),
                badge_bg: Color32::from_rgba_unmultiplied(200, 64, 64, 38),
                message: Color32::from_rgb(160, 42, 42),
            },
        }
    }
}

fn draw_log_row(ui: &mut egui::Ui, entry: &LogEntry, dark: bool) {
    let width = ui.available_width();
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, LOG_ROW_HEIGHT), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let style = level_style(entry.level, dark);
    {
        let painter = ui.painter();
        if matches!(entry.level, LogLevel::Warn | LogLevel::Error) {
            painter.rect_filled(rect, 3.0, style.badge_bg.gamma_multiply(0.32));
        }
        painter.text(
            egui::pos2(rect.left() + 4.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!(
                "{:02}:{:02}:{:02}",
                entry.time.0, entry.time.1, entry.time.2
            ),
            egui::FontId::monospace(10.0),
            style.time,
        );
        let badge_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 62.0, rect.top() + 2.5),
            egui::vec2(58.0, LOG_ROW_HEIGHT - 5.0),
        );
        painter.rect_filled(badge_rect, 3.0, style.badge_bg);
        painter.text(
            badge_rect.center(),
            egui::Align2::CENTER_CENTER,
            level_badge(entry.level),
            egui::FontId::monospace(9.5),
            style.badge_fg,
        );
        let msg_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 128.0, rect.top()),
            egui::pos2(rect.right(), rect.bottom()),
        );
        let text_painter = painter.with_clip_rect(msg_rect);
        text_painter.text(
            egui::pos2(msg_rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            &entry.message,
            egui::FontId::monospace(11.0),
            style.message,
        );
    }
    if entry.level == LogLevel::Warn {
        response.on_hover_text(format!(
            "{}\n\nЖёлтая строка («ВАЖНО») — предупреждение: перевод продолжается, но на это стоит обратить внимание.",
            entry.message
        ));
    } else {
        response.on_hover_text(entry.message.as_str());
    }
}

fn sparkline(ui: &mut egui::Ui, values: &[f32], dark: bool) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(88.0, 18.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let accent = accent_color(dark);
    let muted = accent.gamma_multiply(0.6);
    let background = if dark {
        Color32::from_rgb(31, 37, 40)
    } else {
        Color32::from_rgb(236, 241, 244)
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3.0, background);
    let max = values.iter().copied().fold(0.0f32, f32::max).max(0.001);
    let count = values.len();
    let gap = 1.0;
    let bar_width = ((rect.width() - 4.0 - gap * (count.saturating_sub(1) as f32))
        / count.max(1) as f32)
        .max(1.0);
    for (index, value) in values.iter().enumerate() {
        let height = ((value / max) * (rect.height() - 4.0)).max(1.5);
        let x = rect.left() + 2.0 + index as f32 * (bar_width + gap);
        let bar = egui::Rect::from_min_max(
            egui::pos2(x, rect.bottom() - 2.0 - height),
            egui::pos2((x + bar_width).min(rect.right() - 1.0), rect.bottom() - 2.0),
        );
        let color = if index + 1 == count { accent } else { muted };
        painter.rect_filled(bar, 1.0, color);
    }
    let avg = values.iter().sum::<f32>() / count.max(1) as f32;
    response.on_hover_text(format!(
        "Скорость по батчам: средняя {avg:.1} стр/с, максимум {max:.1} стр/с"
    ));
}

/// Локальное время HH:MM:SS (Windows: GetLocalTime, иначе UTC).
fn local_hms() -> (u32, u32, u32) {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTime);
        }
        let mut now = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        // SAFETY: GetLocalTime заполняет структуру SYSTEMTIME текущим локальным временем.
        unsafe { GetLocalTime(&mut now) };
        (now.hour as u32, now.minute as u32, now.second as u32)
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let day = secs % 86_400;
        (
            (day / 3600) as u32,
            ((day % 3600) / 60) as u32,
            (day % 60) as u32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{SortKey, compare_mods, local_hms, plural_lines};
    use crate::model::ModEntry;

    fn book_mod(name: &str, total: usize, done: usize) -> ModEntry {
        let mut m = ModEntry::new(std::path::PathBuf::from(format!("{name}.jar")));
        m.name = name.to_string();
        m.book_total = total;
        m.book_done = done;
        m
    }

    #[test]
    fn sort_by_books_done_puts_unfinished_first() {
        let done = book_mod("Done", 2, 2);
        let one_of_one = book_mod("One", 1, 0);
        let one_of_five = book_mod("Five", 5, 4);
        let half = book_mod("Half", 4, 2);

        let mut mods = vec![
            done.clone(),
            half.clone(),
            one_of_five.clone(),
            one_of_one.clone(),
        ];
        mods.sort_by(|a, b| compare_mods(a, b, SortKey::BooksDone));
        let names: Vec<&str> = mods.iter().map(|m| m.name.as_str()).collect();
        // Меньше всего осталось у готовой книги; при равном остатке — где книг меньше.
        assert_eq!(names, ["Done", "One", "Five", "Half"]);

        mods.sort_by(|a, b| compare_mods(b, a, SortKey::BooksDone));
        let names: Vec<&str> = mods.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Half", "Five", "One", "Done"]);
    }

    #[test]
    fn plural_lines_forms() {
        assert_eq!(plural_lines(1), "строка");
        assert_eq!(plural_lines(2), "строки");
        assert_eq!(plural_lines(5), "строк");
        assert_eq!(plural_lines(11), "строк");
        assert_eq!(plural_lines(21), "строка");
        assert_eq!(plural_lines(40), "строк");
        assert_eq!(plural_lines(112), "строк");
    }

    #[test]
    fn local_time_is_valid() {
        let (hours, minutes, seconds) = local_hms();
        assert!(hours < 24 && minutes < 60 && seconds < 60);
    }
}
