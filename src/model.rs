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
    /// Страниц книг Patchouli, найденных при сканировании.
    pub book_pages: usize,
    /// Переводимых строк в этих страницах.
    pub book_strings: usize,
    /// Страниц книг, которые нужно перевести (нет ru_ru и книга включена).
    pub book_todo: usize,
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
            book_pages: 0,
            book_strings: 0,
            book_todo: 0,
            selected: true,
            error: None,
        }
    }

    pub fn has_langs(&self) -> bool {
        !self.namespaces.is_empty()
    }

    /// В моде есть что переводить: языковые файлы или страницы книг Patchouli.
    pub fn has_content(&self) -> bool {
        self.has_langs() || self.book_pages > 0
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

pub fn source_conflicts(mods: &[ModEntry]) -> Vec<(String, String, String, String)> {
    let mut sources: BTreeMap<(String, String), (String, String)> = BTreeMap::new();
    let mut conflicts = Vec::new();
    for mod_entry in mods {
        for namespace in &mod_entry.namespaces {
            for (key, source) in &namespace.entries {
                let identity = (namespace.namespace.clone(), key.clone());
                match sources.entry(identity.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert((mod_entry.name.clone(), source.clone()));
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        let (previous_mod, previous_source) = entry.get();
                        if previous_source != source {
                            conflicts.push((
                                identity.0,
                                identity.1,
                                previous_mod.clone(),
                                mod_entry.name.clone(),
                            ));
                            entry.insert((previous_mod.clone(), previous_source.clone()));
                        }
                    }
                }
            }
        }
    }
    conflicts.sort();
    conflicts.dedup();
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

/// Сводка по книгам Patchouli для выбранных модов: (страниц, строк, страниц к переводу).
pub fn books_summary(mods: &[ModEntry], selected_only: bool) -> (usize, usize, usize) {
    let mut pages = 0;
    let mut strings = 0;
    let mut todo = 0;
    for m in mods {
        if selected_only && !m.selected {
            continue;
        }
        if m.error.is_some() {
            continue;
        }
        pages += m.book_pages;
        strings += m.book_strings;
        todo += m.book_todo;
    }
    (pages, strings, todo)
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

    #[test]
    fn source_conflict_detects_different_sources_for_same_key() {
        let mut first = entry("Mod A", true);
        first.namespaces = vec![NamespaceLangs {
            namespace: "minecraft".to_string(),
            entries: vec![("item.name".to_string(), "Hello".to_string())],
            mod_existing: BTreeMap::new(),
            existing: BTreeMap::new(),
        }];
        let mut second = entry("Mod B", true);
        second.namespaces = vec![NamespaceLangs {
            namespace: "minecraft".to_string(),
            entries: vec![("item.name".to_string(), "Greetings".to_string())],
            mod_existing: BTreeMap::new(),
            existing: BTreeMap::new(),
        }];

        let conflicts = source_conflicts(&[first, second]);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].0, "minecraft");
        assert_eq!(conflicts[0].1, "item.name");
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
}
