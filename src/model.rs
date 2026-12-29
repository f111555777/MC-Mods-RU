use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default)]
pub struct NamespaceLangs {
    pub namespace: String,
    /// Исходные (английские) строки в порядке файла.
    pub entries: Vec<(String, String)>,
    /// Уже существующий русский перевод из мода (без пакета).
    pub mod_existing: BTreeMap<String, String>,
    /// Уже существующий русский перевод (из мода и/или выбранного пакета).
    pub existing: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct ModEntry {
    /// Полный путь к jar (нужен, чтобы переоткрыть архив при переводе книг).
    pub source_path: PathBuf,
    pub file_name: String,
    pub name: String,
    pub mod_id: String,
    pub version: String,
    pub namespaces: Vec<NamespaceLangs>,
    /// Всего строк в моде.
    pub strings: usize,
    /// Строк, требующих перевода (без учёта существующего перевода).
    pub todo: usize,
    /// Строк, взятых из постоянной библиотеки.
    pub library_strings: usize,
    /// Строк, взятых из модели-кэша текущего прогона.
    pub cache_strings: usize,
    /// Всего книг Patchouli в моде (без шаблонов и отключённых книг).
    pub book_total: usize,
    /// Книг, переведённых полностью (ru_ru в jar/паке или всё покрыто кэшем/языком).
    pub book_done: usize,
    /// Страниц книг с литеральным текстом.
    pub book_pages: usize,
    /// Страниц, перевод которых уже готов (jar/пак/кэш).
    pub book_pages_done: usize,
    /// Переводимых строк в этих страницах.
    pub book_strings: usize,
    /// Строк, которые ещё нужно перевести (нет в jar/паке/кэше).
    pub book_strings_todo: usize,
    /// Страниц книг, которые нужно перевести (не покрыты jar/паком/кэшем).
    pub book_todo: usize,
    /// Страниц книг, которые нужно записать или обновить в ресурспаке.
    pub book_pages_write: usize,
    /// Синтетическая запись FTB Quests (`source_path` — папка `config/ftbquests/quests`).
    pub is_quests: bool,
    /// Квесты в legacy-формате 1.20.1 (правка глав на месте).
    pub quest_legacy: bool,
    /// Ключей квестов с переводимым текстом.
    pub quest_keys: usize,
    /// Ключей, покрытых русским переводом или кэшем.
    pub quest_keys_done: usize,
    /// Переводимых строк в квестах.
    pub quest_strings: usize,
    /// Строк квестов, которых нет ни в переводе, ни в кэше.
    pub quest_strings_todo: usize,
    /// Ключей/полей, которые нужно записать или обновить.
    pub quest_keys_write: usize,
    pub selected: bool,
    pub error: Option<String>,
}

impl ModEntry {
    pub fn new(path: PathBuf) -> Self {
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let name = file_name
            .strip_suffix(".jar")
            .or_else(|| file_name.strip_suffix(".JAR"))
            .or_else(|| {
                let lower = file_name.to_lowercase();
                lower
                    .ends_with(".jar")
                    .then(|| &file_name[..file_name.len() - 4])
            })
            .unwrap_or(&file_name)
            .to_string();
        Self {
            source_path: path,
            file_name,
            name,
            mod_id: String::new(),
            version: String::new(),
            namespaces: Vec::new(),
            strings: 0,
            todo: 0,
            library_strings: 0,
            cache_strings: 0,
            book_total: 0,
            book_done: 0,
            book_pages: 0,
            book_pages_done: 0,
            book_strings: 0,
            book_strings_todo: 0,
            book_todo: 0,
            book_pages_write: 0,
            is_quests: false,
            quest_legacy: false,
            quest_keys: 0,
            quest_keys_done: 0,
            quest_strings: 0,
            quest_strings_todo: 0,
            quest_keys_write: 0,
            selected: true,
            error: None,
        }
    }

    pub fn has_langs(&self) -> bool {
        !self.namespaces.is_empty()
    }

    /// В моде есть что переводить: языковые файлы, книги Patchouli или квесты.
    pub fn has_content(&self) -> bool {
        self.has_langs() || self.book_total > 0 || self.book_pages > 0 || self.is_quests
    }

    /// Строки, которые показывает таблица в столбце «Строк» (у квестов — свои).
    pub fn display_strings(&self) -> usize {
        if self.is_quests {
            self.quest_strings
        } else {
            self.strings
        }
    }

    /// Строки, которые таблица показывает в столбце «К переводу».
    pub fn display_todo(&self) -> usize {
        if self.is_quests {
            self.quest_strings_todo
        } else {
            self.todo
        }
    }

    /// Осталось перевести книг целиком.
    pub fn books_todo(&self) -> usize {
        self.book_total.saturating_sub(self.book_done)
    }

    /// Есть работа по книгам: есть что перевести или что дописать в ресурспак.
    pub fn has_book_work(&self) -> bool {
        self.book_todo > 0 || self.book_pages_write > 0
    }

    /// Есть работа по квестам: перевести строки или записать/обновить ключи.
    pub fn has_quest_work(&self) -> bool {
        self.is_quests && (self.quest_strings_todo > 0 || self.quest_keys_write > 0)
    }

    /// Моду ещё есть что делать: строки интерфейса, книги или квесты.
    pub fn needs_work(&self) -> bool {
        self.todo > 0 || self.has_book_work() || self.has_quest_work()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub mods: Vec<ModEntry>,
    pub warnings: Vec<String>,
    pub jars_without_lang: usize,
}

/// Уровень записи журнала (используется и для всплывающих уведомлений).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogLevel {
    #[default]
    Info,
    Ok,
    Model,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub level: LogLevel,
    pub message: String,
}

impl LogLine {
    pub fn new(level: LogLevel, message: impl Into<String>) -> Self {
        Self {
            level,
            message: message.into(),
        }
    }
}

/// Этап работы, который показывается в живой строке статуса.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Prepare,
    Request,
    RetryWait,
    Verify,
    Recover,
    Save,
    Books,
    Quests,
    Build,
}

/// Прогресс перевода с сохранением в файл.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Progress {
    pub total: usize,
    pub done: usize,
    pub label: String,
    #[serde(skip)]
    pub started: Option<std::time::Instant>,
    /// Папка, в которую записываем прогресс.
    pub progress_dir: Option<PathBuf>,

    // Живые данные для строки статуса: в progress.json не пишутся.
    #[serde(skip)]
    pub phase: Phase,
    #[serde(skip)]
    pub phase_started: Option<std::time::Instant>,
    #[serde(skip)]
    pub phase_deadline: Option<std::time::Instant>,
    /// Номер текущего батча (с 1; 0 — батчи ещё не начались).
    #[serde(skip)]
    pub batch_index: usize,
    #[serde(skip)]
    pub batch_total: usize,
    #[serde(skip)]
    pub batch_size: usize,
    #[serde(skip)]
    pub model: String,
    #[serde(skip)]
    pub attempt: u32,
    #[serde(skip)]
    pub max_attempts: u32,
    #[serde(skip)]
    pub translated_now: usize,
    #[serde(skip)]
    pub retries: usize,
    #[serde(skip)]
    pub recovered: usize,
    #[serde(skip)]
    pub lost: usize,
    #[serde(skip)]
    pub cache_hits: usize,
    #[serde(skip)]
    pub library_hits: usize,
    #[serde(skip)]
    pub skipped: usize,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f32 / self.total as f32).clamp(0.0, 1.0)
        }
    }

    pub fn eta(&self) -> Option<f64> {
        let started = self.started?;
        if self.done == 0 || self.total == 0 {
            return None;
        }
        let elapsed = started.elapsed().as_secs_f64();
        let per_item = elapsed / self.done as f64;
        Some(per_item * (self.total - self.done) as f64)
    }

    /// Сохраняет прогресс в файл.
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = self
            .progress_dir
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("progress_dir not set"))?;
        std::fs::create_dir_all(dir)?;
        let path = dir.join("progress.json");
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, &json)?;
        Ok(())
    }

    /// Загружает прогресс из файла.
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut prog: Progress = serde_json::from_str(&text)?;
        prog.progress_dir = path.parent().map(std::path::Path::to_path_buf);
        prog.started = None;
        Ok(prog)
    }

    pub fn clear(&self) -> anyhow::Result<()> {
        let dir = self
            .progress_dir
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("progress_dir not set"))?;
        match std::fs::remove_file(dir.join("progress.json")) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

pub fn format_duration(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{} ч {} мин", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} мин {} с", s / 60, s % 60)
    } else {
        format!("{s} с")
    }
}

/// Один ключ локализации встречается в нескольких выбранных модах, но с разным
/// английским исходником. В ресурспак попадёт только один перевод — вариант
/// мода, который идёт позже в порядке сканирования (именно он перезаписывает
/// ключ при слиянии namespace).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceConflict {
    pub namespace: String,
    pub key: String,
    /// Все выбранные моды с этим ключом в порядке сканирования: (мод, исходник).
    pub variants: Vec<(String, String)>,
    /// Мод, чей исходник реально используется при переводе (последний по порядку).
    pub winner_mod: String,
    pub winner_source: String,
}

/// Конфликты исходников только среди выбранных модов без ошибок.
/// Возвращает по одной записи на ключ, отсортировано по namespace/key.
pub fn source_conflicts(mods: &[ModEntry]) -> Vec<SourceConflict> {
    let mut by_key: BTreeMap<(String, String), Vec<(String, String)>> = BTreeMap::new();
    for mod_entry in mods {
        if !mod_entry.selected || mod_entry.error.is_some() {
            continue;
        }
        for namespace in &mod_entry.namespaces {
            for (key, source) in &namespace.entries {
                by_key
                    .entry((namespace.namespace.clone(), key.clone()))
                    .or_default()
                    .push((mod_entry.name.clone(), source.clone()));
            }
        }
    }
    let mut conflicts = Vec::new();
    for ((namespace, key), variants) in by_key {
        let Some((_, first_source)) = variants.first() else {
            continue;
        };
        if variants.iter().all(|(_, source)| source == first_source) {
            continue;
        }
        let Some((winner_mod, winner_source)) = variants.last().cloned() else {
            continue;
        };
        // Все варианты совпадают — конфликта нет; иначе сохраняем
        // участников в порядке сканирования и победителя (последнего).
        conflicts.push(SourceConflict {
            namespace,
            key,
            variants,
            winner_mod,
            winner_source,
        });
    }
    conflicts
}

pub fn lang_summary(mods: &[ModEntry], selected_only: bool) -> (usize, usize, usize) {
    let mut jars = 0;
    let mut strings = 0;
    let mut todo = 0;
    for m in mods {
        if selected_only && !m.selected {
            continue;
        }
        if !m.has_langs() || m.error.is_some() {
            continue;
        }
        jars += 1;
        strings += m.strings;
        todo += m.todo;
    }
    (jars, strings, todo)
}

/// Сводка по книгам Patchouli для выбранных модов.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BooksSummary {
    pub books: usize,
    pub books_done: usize,
    pub pages: usize,
    pub pages_done: usize,
    pub pages_todo: usize,
    pub pages_write: usize,
    pub strings: usize,
    pub strings_todo: usize,
}

impl BooksSummary {
    pub fn books_todo(&self) -> usize {
        self.books.saturating_sub(self.books_done)
    }
}

pub fn books_summary(mods: &[ModEntry], selected_only: bool) -> BooksSummary {
    let mut out = BooksSummary::default();
    for m in mods {
        if selected_only && !m.selected {
            continue;
        }
        if m.error.is_some() {
            continue;
        }
        out.books += m.book_total;
        out.books_done += m.book_done;
        out.pages += m.book_pages;
        out.pages_done += m.book_pages_done;
        out.pages_todo += m.book_todo;
        out.pages_write += m.book_pages_write;
        out.strings += m.book_strings;
        out.strings_todo += m.book_strings_todo;
    }
    out
}

/// Сводка по квестам FTB Quests для выбранных записей.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuestsSummary {
    pub keys: usize,
    pub keys_done: usize,
    pub strings: usize,
    pub strings_todo: usize,
    pub keys_write: usize,
}

impl QuestsSummary {
    /// Есть работа: перевести строки или записать ключи.
    pub fn has_work(&self) -> bool {
        self.strings_todo > 0 || self.keys_write > 0
    }
}

pub fn quests_summary(mods: &[ModEntry], selected_only: bool) -> QuestsSummary {
    let mut out = QuestsSummary::default();
    for m in mods {
        if selected_only && !m.selected {
            continue;
        }
        if m.error.is_some() || !m.is_quests {
            continue;
        }
        out.keys += m.quest_keys;
        out.keys_done += m.quest_keys_done;
        out.strings += m.quest_strings;
        out.strings_todo += m.quest_strings_todo;
        out.keys_write += m.quest_keys_write;
    }
    out
}

/// Имя пака по выбранным модам: «Название (RU)», для нескольких — «Первый + N (RU)»,
/// где N — сколько ещё модов кроме первого.
pub fn suggested_pack_name(mods: &[ModEntry]) -> String {
    let mut seen = HashSet::new();
    let mut names: Vec<&str> = Vec::new();
    for m in mods {
        if !m.selected || m.error.is_some() {
            continue;
        }
        let name = m.name.trim();
        if name.is_empty() {
            continue;
        }
        if seen.insert(name.to_lowercase()) {
            names.push(name);
        }
    }
    match names.len() {
        0 => "mody-ru (RU)".to_string(),
        1 => format!("{} (RU)", names[0]),
        n => format!("{} + {} (RU)", names[0], n - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, selected: bool) -> ModEntry {
        let mut m = ModEntry::new(std::path::PathBuf::from(format!("{name}.jar")));
        m.name = name.to_string();
        m.selected = selected;
        m
    }

    #[test]
    fn pack_name_single_mod() {
        assert_eq!(
            suggested_pack_name(&[entry("Apotheosis", true)]),
            "Apotheosis (RU)"
        );
    }

    #[test]
    fn pack_name_several_mods() {
        let mods = [
            entry("Apotheosis", true),
            entry("Create", true),
            entry("Iron Chests", true),
        ];
        assert_eq!(suggested_pack_name(&mods), "Apotheosis + 2 (RU)");
    }

    #[test]
    fn pack_name_many_mods() {
        let mods: Vec<ModEntry> = ["A", "B", "C", "D", "E", "F"]
            .iter()
            .map(|name| entry(name, true))
            .collect();
        assert_eq!(suggested_pack_name(&mods), "A + 5 (RU)");
    }

    fn source_entries(name: &str, selected: bool, entries: &[(&str, &str)]) -> ModEntry {
        let mut m = entry(name, selected);
        m.namespaces = vec![NamespaceLangs {
            namespace: "minecraft".to_string(),
            entries: entries
                .iter()
                .map(|(key, source)| (key.to_string(), source.to_string()))
                .collect(),
            mod_existing: BTreeMap::new(),
            existing: BTreeMap::new(),
        }];
        m
    }

    #[test]
    fn source_conflict_detects_different_sources_for_same_key() {
        let first = source_entries("Mod A", true, &[("item.name", "Hello")]);
        let second = source_entries("Mod B", true, &[("item.name", "Greetings")]);

        let conflicts = source_conflicts(&[first, second]);
        assert_eq!(conflicts.len(), 1);
        let conflict = &conflicts[0];
        assert_eq!(conflict.namespace, "minecraft");
        assert_eq!(conflict.key, "item.name");
        assert_eq!(
            conflict.variants,
            vec![
                ("Mod A".to_string(), "Hello".to_string()),
                ("Mod B".to_string(), "Greetings".to_string()),
            ]
        );
        assert_eq!(conflict.winner_mod, "Mod B");
        assert_eq!(conflict.winner_source, "Greetings");
    }

    #[test]
    fn source_conflict_ignores_identical_sources_and_unselected_mods() {
        let first = source_entries("Mod A", true, &[("item.name", "Hello")]);
        let same = source_entries("Mod B", true, &[("item.name", "Hello")]);
        let unselected = source_entries("Mod C", false, &[("item.name", "Other")]);
        let errors = {
            let mut m = source_entries("Broken", true, &[("item.name", "Broken")]);
            m.error = Some("битый jar".to_string());
            m
        };
        assert!(source_conflicts(&[first, same, unselected, errors]).is_empty());
    }

    #[test]
    fn source_conflict_winner_is_last_selected_mod() {
        let first = source_entries("Mod A", true, &[("item.name", "Hello")]);
        let second = source_entries("Mod B", true, &[("item.name", "Greetings")]);
        let third = source_entries("Mod C", true, &[("item.name", "Greetings")]);

        let conflicts = source_conflicts(&[first, second, third]);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].winner_mod, "Mod C");
        assert_eq!(conflicts[0].variants.len(), 3);
    }

    #[test]
    fn pack_name_ignores_unselected_and_duplicates() {
        let mods = [
            entry("Jei", true),
            entry("JEI", true),
            entry("Hidden", false),
        ];
        assert_eq!(suggested_pack_name(&mods), "Jei (RU)");
    }

    #[test]
    fn books_summary_and_work_flags_count_selected_only() {
        let mut partial = entry("Apotheosis", true);
        partial.book_total = 2;
        partial.book_done = 1;
        partial.book_pages = 5;
        partial.book_pages_done = 3;
        partial.book_todo = 2;
        partial.book_pages_write = 1;
        partial.book_strings = 12;
        partial.book_strings_todo = 4;
        let mut hidden = entry("Hidden", false);
        hidden.book_total = 1;
        hidden.book_done = 1;
        hidden.book_pages = 4;
        let mut broken = entry("Broken", true);
        broken.error = Some("boom".to_string());
        broken.book_total = 3;

        let selected = books_summary(std::slice::from_ref(&partial), true);
        assert_eq!(selected.books, 2);
        assert_eq!(selected.books_done, 1);
        assert_eq!(selected.books_todo(), 1);
        assert_eq!(selected.pages, 5);
        assert_eq!(selected.pages_done, 3);
        assert_eq!(selected.pages_todo, 2);
        assert_eq!(selected.pages_write, 1);
        assert_eq!(selected.strings, 12);
        assert_eq!(selected.strings_todo, 4);

        let all = books_summary(&[partial.clone(), hidden.clone(), broken], false);
        assert_eq!(all.books, 3);
        assert_eq!(all.books_done, 2);
        assert_eq!(all.pages, 9);
        assert_eq!(all.pages_done, 3);

        assert!(partial.has_book_work());
        assert!(partial.needs_work());
        assert!(!hidden.needs_work());

        // Книга с lang-ключами: страниц нет, но в моде ещё есть строки интерфейса.
        let mut i18n = entry("I18n", true);
        i18n.book_total = 1;
        i18n.todo = 1;
        assert!(i18n.needs_work());

        // Готовая книга, страницы которой надо только дописать в ресурспак.
        let mut write_only = entry("Write", true);
        write_only.book_total = 1;
        write_only.book_done = 1;
        write_only.book_pages_write = 1;
        assert!(write_only.has_book_work());
        assert!(write_only.needs_work());
        write_only.book_pages_write = 0;
        assert!(!write_only.has_book_work());
        assert!(!write_only.needs_work());
    }
}
