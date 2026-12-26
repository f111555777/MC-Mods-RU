//! Перевод квестов FTB Quests.
//!
//! Два формата:
//! - modern (FTB Quests 1.21+): тексты вынесены в `config/ftbquests/quests/lang`.
//!   Английские ключи читаются из `en_us.snbt` и/или каталога `en_us/`, готовый
//!   русский — из `ru_ru.snbt` и/или `ru_ru/`. Перевод пишется в `ru_ru.snbt`
//!   (его читает и ванильный FTB Quests, и мод Lang Splitter), а испорченные
//!   значения в уже существующих split-файлах `ru_ru/...` обновляются там же,
//!   чтобы сплиттер не перекрыл свежий перевод старым английским.
//! - legacy (FTB Quests 1.20.1): тексты лежат прямо в `chapters/*.snbt`,
//!   `chapter_groups.snbt`, `data.snbt`, `reward_tables/*.snbt`. Меняем только
//!   строковые литералы полей `title`/`subtitle`/`description`/... точечно по
//!   байтовым спанам парсера, остальной файл не трогаем.
//!
//! Во всех случаях перед изменением существующего файла рядом создаётся
//! резервная копия `<имя>.mcmod-ru.bak` (один раз), запись идёт через `.tmp`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Instant;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::books::{BatchTranslate, translate_one};
use crate::model::{LogLevel, LogLine, ModEntry, Phase, Progress};
use crate::providers::{Translator, translation_valid};
use crate::settings::Settings;
use crate::snbt::{self, ListKind, Node, Snbt};
use crate::text::{has_cyrillic, strip_tokens};
use crate::translate::{
    Cache, Event, Miss, PromptKind, make_batches, miss_label, request_many_ex, short,
};

const QUEST_CHAR_BUDGET: usize = 4200;
const MAX_LANG_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Формат квестов в каталоге `config/ftbquests/quests`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuestMode {
    #[default]
    None,
    /// FTB Quests 1.21+: переводы в `lang/en_us*` -> `lang/ru_ru*`.
    Modern,
    /// FTB Quests 1.20.1: тексты внутри глав, правим на месте.
    Legacy,
}

impl QuestMode {
    pub fn label(self) -> &'static str {
        match self {
            QuestMode::None => "нет",
            QuestMode::Modern => "1.21+ (lang)",
            QuestMode::Legacy => "1.20.1 (главы)",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuestCounts {
    /// Текстовых ключей (modern) или полей (legacy) с переводимыми строками.
    pub keys: usize,
    /// Ключей/полей, полностью покрытых русским переводом или кэшем.
    pub keys_done: usize,
    /// Переводимых строк (элементов списков считаем по одной).
    pub strings: usize,
    /// Строк, которых нет ни в русском переводе, ни в кэше.
    pub strings_todo: usize,
    /// Ключей/полей, которые нужно записать или обновить в файлах квестов.
    pub keys_write: usize,
}

#[derive(Clone, Debug, Default)]
pub struct QuestScan {
    pub mode: QuestMode,
    pub counts: QuestCounts,
    pub warnings: Vec<String>,
}

/// Переносит итоги сканирования квестов в синтетический `ModEntry`.
pub fn make_entry(quests_dir: &Path, scan: &QuestScan) -> ModEntry {
    let mut entry = ModEntry::new(quests_dir.to_path_buf());
    entry.file_name = "FTB Quests".to_string();
    entry.name = "FTB Quests".to_string();
    entry.mod_id = "ftbquests".to_string();
    entry.is_quests = true;
    entry.quest_legacy = scan.mode == QuestMode::Legacy;
    entry.quest_keys = scan.counts.keys;
    entry.quest_keys_done = scan.counts.keys_done;
    entry.quest_strings = scan.counts.strings;
    entry.quest_strings_todo = scan.counts.strings_todo;
    entry.quest_keys_write = scan.counts.keys_write;
    entry
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum QuestText {
    Single(String),
    List(Vec<String>),
}

impl QuestText {
    fn item(&self, index: usize) -> Option<&str> {
        match self {
            QuestText::Single(text) => (index == 0).then_some(text.as_str()),
            QuestText::List(items) => items.get(index).map(String::as_str),
        }
    }

    /// Покрывает ли этот русский текст все переводимые элементы исходника.
    fn covers(&self, source: &QuestText) -> bool {
        match (source, self) {
            (QuestText::Single(_), QuestText::Single(_)) => {}
            (QuestText::List(src), QuestText::List(ru)) if src.len() == ru.len() => {}
            _ => return false,
        }
        translatable_items(source).all(|(index, text)| self.item_covers(source, index, text))
    }

    fn item_covers(&self, source: &QuestText, index: usize, text: &str) -> bool {
        match (source, self) {
            (QuestText::Single(_), QuestText::Single(translated)) => {
                quest_translation_valid(text, translated)
            }
            (QuestText::List(src), QuestText::List(ru)) if src.len() == ru.len() => {
                quest_translation_valid(text, &ru[index])
            }
            _ => false,
        }
    }
}

/// Переводимые элементы значения: `(индекс, исходная строка)`.
fn translatable_items(value: &QuestText) -> impl Iterator<Item = (usize, &str)> {
    let single = match value {
        QuestText::Single(text) => Some(text.as_str()),
        QuestText::List(_) => None,
    };
    let list = match value {
        QuestText::List(items) => Some(items.as_slice()),
        QuestText::Single(_) => None,
    };
    single
        .into_iter()
        .enumerate()
        .filter(|(_, text)| quest_needs_translation(text))
        .chain(
            list.into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, text)| quest_needs_translation(text))
                .map(|(i, s)| (i, s.as_str())),
        )
}

fn newline_count(text: &str) -> usize {
    text.matches('\n').count()
}

/// Валиден ли готовый перевод строки квеста. Литеральные `\n` и коды `&x`
/// защищены общими токенами (`text::protect`), поэтому `translation_valid`
/// уже проверяет их число; здесь дополнительно требуем те же переводы строк.
fn quest_translation_valid(source: &str, translated: &str) -> bool {
    !translated.trim().is_empty()
        && newline_count(source) == newline_count(translated)
        && translation_valid(source, translated)
}

/// Нужно ли переводить строку квеста.
fn quest_needs_translation(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = strip_tokens(trimmed);
    if !stripped.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    if has_cyrillic(&stripped) {
        return false;
    }
    // Значения-ключи lang (`{atm9.quest...}`) и вставки `{@pagebreak}`/`{image:...}`
    // после strip_tokens не содержат латиницы; на всякий случай отсекаем целиком
    // фигурные значения.
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return false;
    }
    // Похоже на id/путь: без пробелов и с `:` или `/`.
    if !trimmed.chars().any(char::is_whitespace)
        && (trimmed.contains(':') || trimmed.contains('/') || trimmed.contains('\\'))
    {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Современный формат: lang/en_us* -> lang/ru_ru*
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct LangMaps {
    /// Итоговая карта локали: корневой файл, поверх него split-файлы.
    entries: BTreeMap<String, QuestText>,
    /// Отдельные файлы: относительное имя внутри `lang/` -> записи файла.
    files: BTreeMap<String, BTreeMap<String, QuestText>>,
    warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct ModernData {
    en: BTreeMap<String, QuestText>,
    ru_root: BTreeMap<String, QuestText>,
    ru_parts: BTreeMap<String, BTreeMap<String, QuestText>>,
    warnings: Vec<String>,
}

fn is_translation_key(key: &str) -> bool {
    let mut parts = key.split('.');
    let (Some(kind), Some(id), Some(sub)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() || kind.is_empty() || id.is_empty() {
        return false;
    }
    matches!(
        sub,
        "title" | "quest_subtitle" | "quest_desc" | "chapter_subtitle"
    )
}

fn node_to_text(node: &Node) -> Option<QuestText> {
    match &node.value {
        Snbt::List(ListKind::Plain, items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(item.as_text()?.to_string());
            }
            Some(QuestText::List(out))
        }
        other => other
            .as_text()
            .map(|text| QuestText::Single(text.to_string())),
    }
}

fn read_snbt_file(path: &Path) -> Result<BTreeMap<String, QuestText>> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("не удалось прочитать {}", path.display()))?;
    if meta.len() > MAX_LANG_FILE_BYTES {
        anyhow::bail!(
            "файл {} слишком большой ({} байт)",
            path.display(),
            meta.len()
        );
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("не удалось прочитать {}", path.display()))?;
    let root = snbt::parse(&text).map_err(|err| anyhow::anyhow!("{err}"))?;
    let Snbt::Compound(entries) = root.value else {
        anyhow::bail!("ожидался составной тег {{...}}");
    };
    let mut out = BTreeMap::new();
    for (key, node) in entries {
        if let Some(value) = node_to_text(&node) {
            out.insert(key, value);
        }
    }
    Ok(out)
}

fn collect_snbt_files(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_snbt_files(&path, base, out);
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.to_lowercase().ends_with(".snbt"))
        {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn load_locale(lang_dir: &Path, locale: &str) -> LangMaps {
    let mut maps = LangMaps::default();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let root = lang_dir.join(format!("{locale}.snbt"));
    if root.is_file() {
        files.push((format!("{locale}.snbt"), root));
    }
    let parts_dir = lang_dir.join(locale);
    if parts_dir.is_dir() {
        let mut parts = Vec::new();
        collect_snbt_files(&parts_dir, lang_dir, &mut parts);
        files.extend(parts);
    }
    for (rel, path) in files {
        match read_snbt_file(&path) {
            Ok(entries) => {
                for (key, value) in &entries {
                    maps.entries.insert(key.clone(), value.clone());
                }
                maps.files.insert(rel, entries);
            }
            Err(err) => maps.warnings.push(format!(
                "Квесты: файл {} не разобран: {err}",
                path.display()
            )),
        }
    }
    maps
}

fn load_modern(quests_dir: &Path) -> ModernData {
    let lang_dir = quests_dir.join("lang");
    let en_all = load_locale(&lang_dir, "en_us");
    let ru_all = load_locale(&lang_dir, "ru_ru");
    let en = en_all
        .entries
        .into_iter()
        .filter(|(key, _)| is_translation_key(key))
        .collect();
    let mut ru_files = ru_all.files;
    let ru_root = ru_files.remove("ru_ru.snbt").unwrap_or_default();
    ModernData {
        en,
        ru_root,
        ru_parts: ru_files,
        warnings: en_all.warnings.into_iter().chain(ru_all.warnings).collect(),
    }
}

/// Существующий русский перевод ключа с учётом порядка загрузки сплиттера:
/// split-файлы `ru_ru/...` перекрывают корневой `ru_ru.snbt`.
fn effective_ru<'a>(data: &'a ModernData, key: &str) -> Option<&'a QuestText> {
    let mut found = data.ru_root.get(key);
    for map in data.ru_parts.values() {
        if let Some(value) = map.get(key) {
            found = Some(value);
        }
    }
    found
}

fn part_has_bad_value(data: &ModernData, key: &str, source: &QuestText) -> bool {
    data.ru_parts
        .values()
        .any(|map| map.get(key).is_some_and(|ru| !ru.covers(source)))
}

fn modern_has_ru(
    data: &ModernData,
    key: &str,
    source: &QuestText,
    index: usize,
    text: &str,
) -> bool {
    effective_ru(data, key).is_some_and(|ru| ru.item_covers(source, index, text))
}

fn cached_valid(cache: Option<&Cache>, source: &str) -> Option<String> {
    cache
        .and_then(|cache| cache.get_valid(source))
        .filter(|hit| quest_translation_valid(source, hit))
        .cloned()
}

fn scan_modern(data: &ModernData, cache: Option<&Cache>) -> QuestCounts {
    let mut counts = QuestCounts::default();
    for (key, source) in &data.en {
        let items: Vec<(usize, &str)> = translatable_items(source).collect();
        if items.is_empty() {
            continue;
        }
        counts.keys += 1;
        counts.strings += items.len();
        let mut todo = 0usize;
        for (index, text) in &items {
            if modern_has_ru(data, key, source, *index, text) {
                continue;
            }
            if cached_valid(cache, text).is_none() {
                todo += 1;
            }
        }
        counts.strings_todo += todo;
        if todo == 0 {
            counts.keys_done += 1;
        }
        let root_ok = data.ru_root.get(key).is_some_and(|ru| ru.covers(source));
        if !root_ok || part_has_bad_value(data, key, source) {
            counts.keys_write += 1;
        }
    }
    counts
}

fn serialize_modern(entries: &BTreeMap<String, QuestText>) -> String {
    if entries.is_empty() {
        return "{}\n".to_string();
    }
    let mut out = String::new();
    out.push_str("{\n");
    for (key, value) in entries {
        out.push('\t');
        snbt::write_key(&mut out, key);
        out.push_str(": ");
        write_quest_text(&mut out, value);
        out.push('\n');
    }
    out.push_str("}\n");
    out
}

fn write_quest_text(out: &mut String, value: &QuestText) {
    match value {
        QuestText::Single(text) => out.push_str(&snbt::quote(text)),
        QuestText::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&snbt::quote(item));
            }
            out.push(']');
        }
    }
}

// ---------------------------------------------------------------------------
// Legacy-формат 1.20.1: тексты внутри глав
// ---------------------------------------------------------------------------

const LEGACY_TEXT_FIELDS: &[&str] = &[
    "title",
    "subtitle",
    "description",
    "chapter_subtitle",
    "lock_message",
    "hover",
];

/// Поддеревья, в которых `title`/`description` — данные предметов/NBT, а не текст.
const LEGACY_SKIP_SUBTREES: &[&str] = &["item", "icon", "tag", "nbt", "id"];

#[derive(Clone, Debug)]
struct LegacyItem {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Clone, Debug)]
struct LegacyField {
    field_id: usize,
    /// Все строковые элементы исходника: английский оригинал из `.mcmod-ru.bak`,
    /// а если бэкапа нет (или структура разошлась) — строки текущего файла.
    source_items: Vec<String>,
    /// Все строковые элементы текущего файла со спанами для точечной замены.
    current_items: Vec<LegacyItem>,
}

#[derive(Clone, Debug)]
struct LegacyFileData {
    rel: String,
    path: PathBuf,
    raw: String,
    fields: Vec<LegacyField>,
}

fn legacy_files(quests_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    for name in ["data.snbt", "chapter_groups.snbt"] {
        let path = quests_dir.join(name);
        if path.is_file() {
            files.push((name.to_string(), path));
        }
    }
    for dir_name in ["chapters", "reward_tables"] {
        let dir = quests_dir.join(dir_name);
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<PathBuf> = read
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.to_lowercase().ends_with(".snbt"))
            })
            .collect();
        names.sort();
        for path in names {
            let rel = format!(
                "{dir_name}/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            );
            files.push((rel, path));
        }
    }
    files
}

/// Строковые элементы текстового поля: у списка — каждый строковый элемент
/// (со своим спаном), у одиночной строки — сам узел.
fn collect_field_items(node: &Node) -> Vec<LegacyItem> {
    let mut items = Vec::new();
    match &node.value {
        Snbt::List(ListKind::Plain, list) => {
            for item in list {
                if let Some(text) = item.as_text() {
                    items.push(LegacyItem {
                        start: item.start,
                        end: item.end,
                        text: text.to_string(),
                    });
                }
            }
        }
        other => {
            if let Some(text) = other.as_text() {
                items.push(LegacyItem {
                    start: node.start,
                    end: node.end,
                    text: text.to_string(),
                });
            }
        }
    }
    items
}

fn walk_legacy_compound(
    entries: &[(String, Node)],
    field_counter: &mut usize,
    out: &mut Vec<(usize, Vec<LegacyItem>)>,
) {
    for (key, node) in entries {
        if LEGACY_TEXT_FIELDS.contains(&key.as_str()) {
            let field_id = *field_counter;
            *field_counter += 1;
            out.push((field_id, collect_field_items(node)));
            continue;
        }
        if LEGACY_SKIP_SUBTREES.contains(&key.as_str()) {
            continue;
        }
        walk_legacy_node(node, field_counter, out);
    }
}

fn walk_legacy_node(
    node: &Node,
    field_counter: &mut usize,
    out: &mut Vec<(usize, Vec<LegacyItem>)>,
) {
    match &node.value {
        Snbt::Compound(entries) => walk_legacy_compound(entries, field_counter, out),
        Snbt::List(ListKind::Plain, items) => {
            for item in items {
                walk_legacy_node(item, field_counter, out);
            }
        }
        _ => {}
    }
}

fn parse_legacy_fields(raw: &str) -> Result<Vec<(usize, Vec<LegacyItem>)>> {
    let parsed = snbt::parse(raw)?;
    let Snbt::Compound(entries) = &parsed.value else {
        anyhow::bail!("ожидался составной тег {{...}}");
    };
    let mut out = Vec::new();
    let mut field_counter = 0usize;
    walk_legacy_compound(entries, &mut field_counter, &mut out);
    Ok(out)
}

fn load_legacy(quests_dir: &Path) -> (Vec<LegacyFileData>, Vec<String>) {
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    for (rel, path) in legacy_files(quests_dir) {
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) => {
                warnings.push(format!(
                    "Квесты: не удалось прочитать {}: {err}",
                    path.display()
                ));
                continue;
            }
        };
        if meta.len() > MAX_LANG_FILE_BYTES {
            warnings.push(format!("Квесты: файл {} слишком большой", path.display()));
            continue;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) => {
                warnings.push(format!(
                    "Квесты: не удалось прочитать {}: {err}",
                    path.display()
                ));
                continue;
            }
        };
        let current_fields = match parse_legacy_fields(&raw) {
            Ok(fields) => fields,
            Err(err) => {
                warnings.push(format!("Квесты: файл {} не разобран: {err}", rel));
                continue;
            }
        };
        // После первой правки рядом лежит оригинал: по нему считаем, сколько
        // всего ключей/строк в файле и что уже переведено, а не только остаток.
        let backup_fields: Option<HashMap<usize, Vec<String>>> =
            std::fs::read_to_string(backup_path(&path))
                .ok()
                .and_then(|text| parse_legacy_fields(&text).ok())
                .map(|fields| {
                    fields
                        .into_iter()
                        .map(|(field_id, items)| {
                            (field_id, items.into_iter().map(|i| i.text).collect())
                        })
                        .collect()
                });
        let mut fields = Vec::with_capacity(current_fields.len());
        for (field_id, current_items) in current_fields {
            let source_items = match backup_fields
                .as_ref()
                .and_then(|map| map.get(&field_id))
                .filter(|items| items.len() == current_items.len())
            {
                Some(items) => items.clone(),
                None => current_items.iter().map(|i| i.text.clone()).collect(),
            };
            fields.push(LegacyField {
                field_id,
                source_items,
                current_items,
            });
        }
        files.push(LegacyFileData {
            rel,
            path,
            raw,
            fields,
        });
    }
    (files, warnings)
}

fn legacy_field_name(file: &LegacyFileData, field_id: usize) -> String {
    format!("{}#{}", file.rel, field_id)
}

/// Переводимые элементы исходника поля: `(индекс, исходная строка)`.
fn legacy_source_items(field: &LegacyField) -> Vec<(usize, &str)> {
    field
        .source_items
        .iter()
        .enumerate()
        .filter(|(_, text)| quest_needs_translation(text))
        .map(|(index, text)| (index, text.as_str()))
        .collect()
}

fn scan_legacy(files: &[LegacyFileData], cache: Option<&Cache>) -> QuestCounts {
    let mut counts = QuestCounts::default();
    for file in files {
        for field in &file.fields {
            let items = legacy_source_items(field);
            if items.is_empty() {
                continue;
            }
            counts.keys += 1;
            counts.strings += items.len();
            let mut todo = 0usize;
            let mut need_write = false;
            for (index, source) in items {
                let current_ok = field
                    .current_items
                    .get(index)
                    .is_some_and(|item| quest_translation_valid(source, &item.text));
                if current_ok {
                    continue;
                }
                need_write = true;
                if cached_valid(cache, source).is_none() {
                    todo += 1;
                }
            }
            counts.strings_todo += todo;
            if todo == 0 {
                counts.keys_done += 1;
            }
            if need_write {
                counts.keys_write += 1;
            }
        }
    }
    counts
}

// ---------------------------------------------------------------------------
// Обнаружение формата и сканирование
// ---------------------------------------------------------------------------

pub fn detect_mode(quests_dir: &Path) -> QuestMode {
    let lang = quests_dir.join("lang");
    if lang.is_dir() {
        let has_en_root = lang.join("en_us.snbt").is_file();
        let has_en_dir = lang
            .join("en_us")
            .is_dir()
            .then(|| {
                let mut found = Vec::new();
                collect_snbt_files(&lang.join("en_us"), &lang, &mut found);
                !found.is_empty()
            })
            .unwrap_or(false);
        if has_en_root || has_en_dir {
            return QuestMode::Modern;
        }
    }
    let has_chapters = quests_dir
        .join("chapters")
        .is_dir()
        .then(|| {
            let mut found = Vec::new();
            collect_snbt_files(&quests_dir.join("chapters"), quests_dir, &mut found);
            !found.is_empty()
        })
        .unwrap_or(false);
    if has_chapters || quests_dir.join("chapter_groups.snbt").is_file() {
        return QuestMode::Legacy;
    }
    QuestMode::None
}

/// Сканирует квесты в каталоге `config/ftbquests/quests`.
pub fn scan(quests_dir: &Path, cache: Option<&Cache>) -> QuestScan {
    let mode = detect_mode(quests_dir);
    match mode {
        QuestMode::None => QuestScan::default(),
        QuestMode::Modern => {
            let data = load_modern(quests_dir);
            QuestScan {
                mode,
                counts: scan_modern(&data, cache),
                warnings: data.warnings,
            }
        }
        QuestMode::Legacy => {
            let (files, warnings) = load_legacy(quests_dir);
            QuestScan {
                mode,
                counts: scan_legacy(&files, cache),
                warnings,
            }
        }
    }
}

/// Все переводимые исходные строки квестов — чтобы чистка кэша их не удалила.
pub fn collect_sources(quests_dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    match detect_mode(quests_dir) {
        QuestMode::None => {}
        QuestMode::Modern => {
            let data = load_modern(quests_dir);
            for source in data.en.values() {
                for (_, text) in translatable_items(source) {
                    out.push(text.to_string());
                }
            }
        }
        QuestMode::Legacy => {
            let (files, _) = load_legacy(quests_dir);
            for file in &files {
                for field in &file.fields {
                    for (_, text) in legacy_source_items(field) {
                        out.push(text.to_string());
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// Запись файлов
// ---------------------------------------------------------------------------

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".mcmod-ru.bak");
    path.with_file_name(name)
}

/// Один раз сохраняет оригинал файла рядом: `<имя>.mcmod-ru.bak`.
fn backup_once(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let bak = backup_path(path);
    if !bak.exists() {
        std::fs::copy(path, &bak)
            .with_context(|| format!("не удалось сохранить резервную копию {}", bak.display()))?;
    }
    Ok(())
}

fn write_atomic(path: &Path, data: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("не удалось создать папку {}", parent.display()))?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, data).with_context(|| format!("не удалось записать {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("не удалось заменить {}", path.display()))?;
    Ok(())
}

fn write_if_changed(path: &Path, before: &str, after: &str) -> Result<bool> {
    if before == after {
        return Ok(false);
    }
    backup_once(path)?;
    write_atomic(path, after)?;
    Ok(true)
}

fn read_text_if_exists(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

// ---------------------------------------------------------------------------
// Перевод
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct QuestMissEntry {
    pub key: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct QuestTranslation {
    pub mode: QuestMode,
    /// Сколько ключей/полей записано или обновлено.
    pub keys: usize,
    /// Сколько переведённых строк записано.
    pub strings: usize,
    pub misses: Vec<QuestMissEntry>,
}

fn log_at(tx: &Sender<Event>, level: LogLevel, message: impl Into<String>) {
    let _ = tx.send(Event::Log(LogLine::new(level, message)));
}

/// Переводит квесты в `quests_dir` и записывает результат на место.
/// `Ok(None)` — отмена пользователем.
pub fn translate_dir(
    quests_dir: &Path,
    settings: &Settings,
    translator: &Translator,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<QuestTranslation>> {
    let mut translate = |texts: &[String], hint: Option<&str>| {
        request_many_ex(translator, texts, hint, PromptKind::Quest, tx)
    };
    translate_dir_with(
        quests_dir,
        settings.batch_size.max(1),
        &mut translate,
        cache,
        tx,
        cancel,
        progress,
    )
}

fn prepare_progress(progress: &mut Progress, total: usize, label: String) {
    progress.total = total;
    progress.done = 0;
    progress.batch_index = 0;
    progress.batch_total = 0;
    progress.batch_size = 0;
    progress.phase = Phase::Quests;
    progress.phase_started = Some(Instant::now());
    progress.phase_deadline = None;
    if progress.started.is_none() {
        progress.started = Some(Instant::now());
    }
    progress.label = label;
    progress.translated_now = 0;
    progress.retries = 0;
    progress.recovered = 0;
    progress.lost = 0;
    progress.skipped = 0;
    progress.cache_hits = 0;
    progress.library_hits = 0;
}

/// Переводит набор уникальных строк батчами, кладёт удачные в кэш,
/// возвращает причины отказов для неудачных.
fn translate_pending(
    pending: &[String],
    batch_size: usize,
    translate: &mut BatchTranslate<'_>,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
    unit_label: &str,
) -> Result<Option<HashMap<String, Miss>>> {
    let mut failed: HashMap<String, Miss> = HashMap::new();
    if pending.is_empty() {
        return Ok(Some(failed));
    }
    let batches = make_batches(pending, batch_size.max(1), QUEST_CHAR_BUDGET);
    progress.batch_total = batches.len();
    progress.batch_index = 0;
    for batch in batches {
        if cancel.load(Ordering::Relaxed) {
            cache.flush();
            return Ok(None);
        }
        let texts: Vec<String> = batch.iter().map(|&index| pending[index].clone()).collect();
        progress.batch_index += 1;
        progress.batch_size = texts.len();
        progress.label = short(&texts[0]);
        let _ = tx.send(Event::Progress(progress.clone()));

        let outcomes = translate(&texts, None);
        let all_absent = outcomes.len() == texts.len()
            && outcomes
                .iter()
                .all(|outcome| matches!(outcome, Err(Miss::Absent)));
        if all_absent {
            for text in &texts {
                failed.insert(text.clone(), Miss::Absent);
            }
            log_at(
                tx,
                LogLevel::Warn,
                format!(
                    "Квесты: батч из {} строк не переведён (нет ответа модели)",
                    texts.len()
                ),
            );
            continue;
        }
        for (text, outcome) in texts.into_iter().zip(outcomes) {
            let outcome = match outcome {
                Ok(value) => Ok(value),
                Err(first) => {
                    let retried = translate_one(&text, first, translate);
                    if retried.is_ok() {
                        log_at(
                            tx,
                            LogLevel::Model,
                            format!(
                                "Квесты: строка переведена повтором после «{}»",
                                miss_label(first)
                            ),
                        );
                    }
                    retried
                }
            };
            match outcome {
                Ok(value) => {
                    cache.put(&text, &value);
                }
                Err(kind) => {
                    failed.insert(text.clone(), kind);
                    log_at(
                        tx,
                        LogLevel::Warn,
                        format!(
                            "Квесты: {unit_label} без перевода ({}): {}",
                            miss_label(kind),
                            short(&text)
                        ),
                    );
                }
            }
        }
        let _ = tx.send(Event::Progress(progress.clone()));
        if progress.batch_index % 5 == 0 {
            cache.flush();
            let _ = progress.save();
        }
    }
    Ok(Some(failed))
}

/// Та же логика, что `translate_dir`, но с подменяемой функцией перевода
/// батча — для тестов без сети.
pub(crate) fn translate_dir_with(
    quests_dir: &Path,
    batch_size: usize,
    translate: &mut BatchTranslate<'_>,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<QuestTranslation>> {
    let mode = detect_mode(quests_dir);
    let result = match mode {
        QuestMode::None => {
            log_at(
                tx,
                LogLevel::Warn,
                format!("Квесты FTB Quests не найдены: {}", quests_dir.display()),
            );
            Some(QuestTranslation {
                mode,
                ..Default::default()
            })
        }
        QuestMode::Modern => translate_modern(
            quests_dir, batch_size, translate, cache, tx, cancel, progress,
        )?,
        QuestMode::Legacy => translate_legacy(
            quests_dir, batch_size, translate, cache, tx, cancel, progress,
        )?,
    };
    Ok(result)
}

fn translate_modern(
    quests_dir: &Path,
    batch_size: usize,
    translate: &mut BatchTranslate<'_>,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<QuestTranslation>> {
    let data = load_modern(quests_dir);
    for warning in &data.warnings {
        log_at(tx, LogLevel::Warn, warning.clone());
    }
    let lang_dir = quests_dir.join("lang");

    // Какие ключи вообще нужно писать и какие строки переводить.
    let mut keys_to_write = 0usize;
    let mut pending: Vec<String> = Vec::new();
    let mut pending_seen: HashSet<String> = HashSet::new();
    for (key, source) in &data.en {
        let items: Vec<(usize, &str)> = translatable_items(source).collect();
        if items.is_empty() {
            continue;
        }
        let root_ok = data.ru_root.get(key).is_some_and(|ru| ru.covers(source));
        let needs_write = !root_ok || part_has_bad_value(&data, key, source);
        if needs_write {
            keys_to_write += 1;
        }
        for (index, text) in items {
            if modern_has_ru(&data, key, source, index, text) {
                continue;
            }
            if cached_valid(Some(cache), text).is_some() {
                continue;
            }
            if pending_seen.insert(text.to_string()) {
                pending.push(text.to_string());
            }
        }
    }

    log_at(
        tx,
        LogLevel::Info,
        format!(
            "Квесты FTB Quests ({}): ключей к записи {} · строк к переводу {}",
            QuestMode::Modern.label(),
            keys_to_write,
            pending.len()
        ),
    );
    prepare_progress(
        progress,
        keys_to_write.max(1),
        "подготовка квестов".to_string(),
    );
    let _ = tx.send(Event::Progress(progress.clone()));

    let Some(failed) = translate_pending(
        &pending,
        batch_size,
        translate,
        cache,
        tx,
        cancel,
        progress,
        "строка",
    )?
    else {
        return Ok(None);
    };

    // Собираем итоговые значения и решаем, что писать.
    let mut final_root = data.ru_root.clone();
    let mut final_parts = data.ru_parts.clone();
    let mut changed_root = false;
    let mut changed_parts: HashSet<String> = HashSet::new();
    let mut misses: Vec<QuestMissEntry> = Vec::new();
    let mut keys_written = 0usize;
    let mut strings_written = 0usize;
    let mut applied = 0usize;

    for (key, source) in &data.en {
        let items: Vec<(usize, &str)> = translatable_items(source).collect();
        if items.is_empty() {
            continue;
        }
        let effective = effective_ru(&data, key);
        // Итоговый текст той же формы, что исходник.
        let mut final_items: Vec<String> = match source {
            QuestText::Single(text) => vec![text.clone()],
            QuestText::List(items) => items.clone(),
        };
        let mut resolved_translatable = 0usize;
        let mut unresolved = 0usize;
        for (index, text) in &items {
            if let Some(ru) = effective {
                if ru.item_covers(source, *index, text) {
                    if let Some(translated) = ru.item(*index) {
                        if let Some(slot) = final_items.get_mut(*index) {
                            *slot = translated.to_string();
                        }
                        resolved_translatable += 1;
                        continue;
                    }
                }
            }
            if let Some(hit) = cached_valid(Some(cache), text) {
                if let Some(slot) = final_items.get_mut(*index) {
                    *slot = hit;
                }
                resolved_translatable += 1;
                continue;
            }
            unresolved += 1;
            let reason = failed.get(*text).copied().unwrap_or(Miss::Absent);
            misses.push(QuestMissEntry {
                key: key.clone(),
                source: (*text).to_string(),
                reason: miss_label(reason).to_string(),
            });
        }
        let final_value = match source {
            QuestText::Single(_) => {
                QuestText::Single(final_items.first().cloned().unwrap_or_default())
            }
            QuestText::List(_) => QuestText::List(final_items),
        };
        // В корневой файл пишем, только если есть что показать по-русски:
        // для строки — она переведена; для списка — хотя бы одна строка.
        let root_changed = resolved_translatable > 0 && final_root.get(key) != Some(&final_value);
        if root_changed {
            final_root.insert(key.clone(), final_value.clone());
        }
        changed_root |= root_changed;

        let mut part_changed = false;
        let all_resolved = unresolved == 0;
        if all_resolved {
            for (rel, map) in final_parts.iter_mut() {
                if let Some(existing) = map.get(key) {
                    if !existing.covers(source) && existing != &final_value {
                        map.insert(key.clone(), final_value.clone());
                        changed_parts.insert(rel.clone());
                        part_changed = true;
                    }
                }
            }
        }
        let key_changed = root_changed || part_changed;
        if key_changed {
            keys_written += 1;
            strings_written += resolved_translatable;
        }

        if !items.is_empty()
            && (root_changed || part_changed || unresolved > 0 || resolved_translatable > 0)
        {
            applied += 1;
            progress.done = applied.min(progress.total);
            progress.label = short(key);
            if applied % 20 == 0 {
                let _ = tx.send(Event::Progress(progress.clone()));
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        cache.flush();
        return Ok(None);
    }

    let mut files_written = 0usize;
    if changed_root {
        let path = lang_dir.join("ru_ru.snbt");
        let before = read_text_if_exists(&path).unwrap_or_default();
        let after = serialize_modern(&final_root);
        if write_if_changed(&path, &before, &after)? {
            files_written += 1;
        }
    }
    let mut part_paths: Vec<&String> = changed_parts.iter().collect();
    part_paths.sort();
    for rel in part_paths {
        let Some(map) = final_parts.get(rel) else {
            continue;
        };
        let path = lang_dir.join(rel);
        let before = read_text_if_exists(&path).unwrap_or_default();
        let after = serialize_modern(map);
        if write_if_changed(&path, &before, &after)? {
            files_written += 1;
        }
    }

    cache.flush();
    progress.done = progress.total;
    progress.batch_index = progress.batch_total;
    progress.label = "квесты готовы".to_string();
    let _ = tx.send(Event::Progress(progress.clone()));
    progress.save().ok();

    let miss_note = if misses.is_empty() {
        String::new()
    } else {
        format!(" · без перевода {}", misses.len())
    };
    log_at(
        tx,
        if files_written > 0 {
            LogLevel::Ok
        } else {
            LogLevel::Warn
        },
        format!(
            "Квесты FTB Quests: обновлено ключей {} · строк {} · файлов {}{}",
            keys_written, strings_written, files_written, miss_note
        ),
    );

    Ok(Some(QuestTranslation {
        mode: QuestMode::Modern,
        keys: keys_written,
        strings: strings_written,
        misses,
    }))
}

fn translate_legacy(
    quests_dir: &Path,
    batch_size: usize,
    translate: &mut BatchTranslate<'_>,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<QuestTranslation>> {
    let (files, warnings) = load_legacy(quests_dir);
    for warning in &warnings {
        log_at(tx, LogLevel::Warn, warning.clone());
    }

    // Строки, которым нужна работа: текущее значение не является валидным
    // переводом исходника (английский остаток, битые маркеры, потерянные коды).
    let mut work: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut fields_to_write: HashSet<(usize, usize)> = HashSet::new();
    let mut pending: Vec<String> = Vec::new();
    let mut pending_seen: HashSet<String> = HashSet::new();
    for (fi, file) in files.iter().enumerate() {
        for (fidx, field) in file.fields.iter().enumerate() {
            for (index, source) in legacy_source_items(field) {
                let current_ok = field
                    .current_items
                    .get(index)
                    .is_some_and(|item| quest_translation_valid(source, &item.text));
                if current_ok {
                    continue;
                }
                fields_to_write.insert((fi, fidx));
                work.push((fi, fidx, index, source.to_string()));
                if cached_valid(Some(cache), source).is_none()
                    && pending_seen.insert(source.to_string())
                {
                    pending.push(source.to_string());
                }
            }
        }
    }

    log_at(
        tx,
        LogLevel::Info,
        format!(
            "Квесты FTB Quests ({}): полей к записи {} · строк к переводу {}",
            QuestMode::Legacy.label(),
            fields_to_write.len(),
            pending.len()
        ),
    );
    prepare_progress(
        progress,
        fields_to_write.len().max(1),
        "подготовка квестов".to_string(),
    );
    let _ = tx.send(Event::Progress(progress.clone()));

    let Some(failed) = translate_pending(
        &pending,
        batch_size,
        translate,
        cache,
        tx,
        cancel,
        progress,
        "строка",
    )?
    else {
        return Ok(None);
    };

    let mut misses: Vec<QuestMissEntry> = Vec::new();
    let mut resolved: HashMap<(usize, usize, usize), String> = HashMap::new();
    for (fi, fidx, index, source) in &work {
        match cached_valid(Some(cache), source) {
            Some(hit) => {
                resolved.insert((*fi, *fidx, *index), hit.clone());
            }
            None => {
                let field_id = files[*fi].fields[*fidx].field_id;
                let reason = failed.get(source).copied().unwrap_or(Miss::Absent);
                misses.push(QuestMissEntry {
                    key: legacy_field_name(&files[*fi], field_id),
                    source: source.clone(),
                    reason: miss_label(reason).to_string(),
                });
            }
        }
    }

    let mut keys_written = 0usize;
    let mut strings_written = 0usize;
    let mut files_written = 0usize;
    let mut processed_fields = 0usize;

    for (fi, file) in files.iter().enumerate() {
        let mut replacements: Vec<(usize, usize, String, usize)> = Vec::new();
        let mut written_fields: HashSet<usize> = HashSet::new();
        for (fidx, field) in file.fields.iter().enumerate() {
            for (index, _) in legacy_source_items(field) {
                let Some(translated) = resolved.get(&(fi, fidx, index)) else {
                    continue;
                };
                let Some(item) = field.current_items.get(index) else {
                    continue;
                };
                if item.text == *translated {
                    continue;
                }
                replacements.push((
                    item.start,
                    item.end,
                    snbt::quote(translated),
                    field.field_id,
                ));
            }
        }
        processed_fields += fields_to_write
            .iter()
            .filter(|(file_idx, _)| *file_idx == fi)
            .count();
        progress.done = processed_fields.min(progress.total);
        if replacements.is_empty() {
            continue;
        }
        // С конца файла, чтобы не сбить байтовые смещения предыдущих спанов.
        replacements.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut out = file.raw.clone();
        for (start, end, quoted, field_id) in &replacements {
            if *start >= *end || *end > out.len() {
                continue;
            }
            out.replace_range(*start..*end, quoted);
            written_fields.insert(*field_id);
        }
        if write_if_changed(&file.path, &file.raw, &out)? {
            files_written += 1;
            keys_written += written_fields.len();
            strings_written += replacements.len();
            let bak = backup_path(&file.path);
            log_at(
                tx,
                LogLevel::Model,
                format!(
                    "Квесты: {} — строк {} (резервная копия: {})",
                    file.rel,
                    replacements.len(),
                    bak.file_name().unwrap_or_default().to_string_lossy()
                ),
            );
        }
        progress.label = short(&file.rel);
        let _ = tx.send(Event::Progress(progress.clone()));
    }

    cache.flush();
    progress.done = progress.total;
    progress.batch_index = progress.batch_total;
    progress.label = "квесты готовы".to_string();
    let _ = tx.send(Event::Progress(progress.clone()));
    progress.save().ok();

    let miss_note = if misses.is_empty() {
        String::new()
    } else {
        format!(" · без перевода {}", misses.len())
    };
    log_at(
        tx,
        if files_written > 0 {
            LogLevel::Ok
        } else {
            LogLevel::Warn
        },
        format!(
            "Квесты FTB Quests: обновлено полей {} · строк {} · файлов {}{}",
            keys_written, strings_written, files_written, miss_note
        ),
    );

    Ok(Some(QuestTranslation {
        mode: QuestMode::Legacy,
        keys: keys_written,
        strings: strings_written,
        misses,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mcmod-quests-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn en_quests() -> &'static str {
        "{\n\tchapter.0A.title: \"Getting Started\"\n\tchapter.0A.chapter_subtitle: [\"The basics\"]\n\tquest.0B.title: \"&7Holystone&r Sword\"\n\tquest.0B.quest_desc: [\"First line \\\\n\\\\nSecond line\", \"{image:atm:textures/a.png width:200 height:100 align:center}\"]\n\tquest.0C.title: \"Create\"\n\tquest.0C.quest_desc: [\"Craft a &6Hammer&r and use it.\"]\n}\n"
    }

    fn full_translations() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("Getting Started", "Начало игры"),
            ("The basics", "Основы"),
            ("&7Holystone&r Sword", "&7Меч из светлого камня&r"),
            (
                "First line \\n\\nSecond line",
                "Первая строка \\n\\nВторая строка",
            ),
            ("Create", "Создай"),
            (
                "Craft a &6Hammer&r and use it.",
                "Создай &6Молот&r и используй его.",
            ),
        ])
    }

    fn map_translator(
        map: HashMap<&'static str, &'static str>,
    ) -> impl FnMut(&[String], Option<&str>) -> Vec<Result<String, Miss>> {
        move |texts, _hint| {
            texts
                .iter()
                .map(|text| {
                    map.get(text.as_str())
                        .map(|value| value.to_string())
                        .ok_or(Miss::Untranslated)
                })
                .collect()
        }
    }

    #[test]
    fn modern_scan_counts_missing_and_untranslated_ru() {
        let dir = temp_dir("modern-scan");
        let lang = dir.join("lang");
        write_file(&lang.join("en_us/chapters/start.snbt"), en_quests());
        // ru_ru.snbt: один валидный перевод и один непереведённый английский.
        write_file(
            &lang.join("ru_ru.snbt"),
            "{\n\tchapter.0A.title: \"Начало игры\"\n\tchapter.0A.chapter_subtitle: [\"The basics\"]\n}\n",
        );
        let cache = Cache::for_tests("quests-modern-scan");
        let scan = scan(&dir, Some(&cache));
        assert_eq!(scan.mode, QuestMode::Modern);
        // 5 ключей с переводимым текстом (chapter.0A.title, chapter_subtitle,
        // quest.0B.title, quest.0B.quest_desc, quest.0C.title, quest.0C.quest_desc) = 6.
        assert_eq!(scan.counts.keys, 6);
        // Строк: Getting Started, The basics, Holystone Sword, First line.., Create, Craft a Hammer = 6.
        assert_eq!(scan.counts.strings, 6);
        // "The basics" в ru не переведено — не считается готовым.
        assert_eq!(scan.counts.strings_todo, 5);
        // chapter.0A.title уже переведён в корне и не требует записи.
        assert_eq!(scan.counts.keys_done, 1);
        // Остальные 5 ключей отсутствуют или невалидны в корне.
        assert_eq!(scan.counts.keys_write, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modern_translate_writes_root_updates_bad_split_part_and_backs_up() {
        let dir = temp_dir("modern-translate");
        let lang = dir.join("lang");
        write_file(&lang.join("en_us/chapters/start.snbt"), en_quests());
        write_file(
            &lang.join("ru_ru.snbt"),
            "{\n\tchapter.0A.title: \"Начало игры\"\n\tchapter.0A.chapter_subtitle: [\"The basics\"]\n}\n",
        );
        write_file(
            &lang.join("ru_ru/chapters/start.snbt"),
            "{\n\tchapter.0A.chapter_subtitle: [\"The basics\"]\n\tquest.0B.title: \"&7Старый ручной перевод&r\"\n}\n",
        );
        let mut cache = Cache::for_tests("quests-modern-translate");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let mut translate = map_translator(full_translations());
        let result = translate_dir_with(
            &dir,
            20,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.mode, QuestMode::Modern);
        // chapter.0A.title уже был валиден в корне и не изменился — записано 5 ключей.
        assert_eq!(result.keys, 5);
        assert!(result.misses.is_empty(), "{:?}", result.misses);
        assert_eq!(result.strings, 5);

        // Корневой ru_ru.snbt: есть все ключи, старый валидный перевод сохранён,
        // непереведённое "The basics" заменено.
        let root = read_snbt_file(&lang.join("ru_ru.snbt")).unwrap();
        assert_eq!(
            root.get("chapter.0A.title"),
            Some(&QuestText::Single("Начало игры".into()))
        );
        assert_eq!(
            root.get("chapter.0A.chapter_subtitle"),
            Some(&QuestText::List(vec!["Основы".into()]))
        );
        assert_eq!(
            root.get("quest.0C.quest_desc"),
            Some(&QuestText::List(vec![
                "Создай &6Молот&r и используй его.".into()
            ]))
        );
        // Защищённые токены и литеральные \n на месте.
        assert_eq!(
            root.get("quest.0B.quest_desc"),
            Some(&QuestText::List(vec![
                "Первая строка \\n\\nВторая строка".into(),
                "{image:atm:textures/a.png width:200 height:100 align:center}".into(),
            ]))
        );
        // Ручной валидный перевод в split-файле не перезаписан.
        let part = read_snbt_file(&lang.join("ru_ru/chapters/start.snbt")).unwrap();
        assert_eq!(
            part.get("quest.0B.title"),
            Some(&QuestText::Single("&7Старый ручной перевод&r".into()))
        );
        // Плохое значение в split-файле исправлено, чтобы сплиттер не перекрыл перевод.
        assert_eq!(
            part.get("chapter.0A.chapter_subtitle"),
            Some(&QuestText::List(vec!["Основы".into()]))
        );
        assert!(lang.join("ru_ru.snbt.mcmod-ru.bak").exists());
        assert!(lang.join("ru_ru/chapters/start.snbt.mcmod-ru.bak").exists());

        // Повторное сканирование: всё готово, работы нет.
        let rescanned = scan(&dir, Some(&cache));
        assert_eq!(rescanned.counts.keys, 6);
        assert_eq!(rescanned.counts.keys_done, 6);
        assert_eq!(rescanned.counts.strings_todo, 0);
        assert_eq!(rescanned.counts.keys_write, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modern_cache_only_work_is_write_only() {
        let dir = temp_dir("modern-cache");
        let lang = dir.join("lang");
        write_file(
            &lang.join("en_us.snbt"),
            "{\n\tquest.01.title: \"Hello there\"\n}\n",
        );
        let mut cache = Cache::for_tests("quests-modern-cache");
        cache.put("Hello there", "Привет, странник");
        let scan = scan(&dir, Some(&cache));
        assert_eq!(scan.counts.keys, 1);
        assert_eq!(scan.counts.keys_done, 1);
        assert_eq!(scan.counts.strings_todo, 0);
        assert_eq!(scan.counts.keys_write, 1);

        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let mut translate = |_texts: &[String], _hint: Option<&str>| -> Vec<Result<String, Miss>> {
            panic!("модель не должна вызываться: всё есть в кэше")
        };
        let result = translate_dir_with(
            &dir,
            20,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.keys, 1);
        assert!(lang.join("ru_ru.snbt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modern_legacy_split_directory_overrides_root_for_coverage() {
        let dir = temp_dir("modern-split-priority");
        let lang = dir.join("lang");
        write_file(
            &lang.join("en_us.snbt"),
            "{\n\tquest.01.title: \"Hello there\"\n}\n",
        );
        // В корне русский, но split-файл содержит английский — сплиттер возьмёт его.
        write_file(
            &lang.join("ru_ru.snbt"),
            "{\n\tquest.01.title: \"Привет, странник\"\n}\n",
        );
        write_file(
            &lang.join("ru_ru/chapters/a.snbt"),
            "{\n\tquest.01.title: \"Hello there\"\n}\n",
        );
        let cache = Cache::for_tests("quests-split-priority");
        let scan = scan(&dir, Some(&cache));
        assert_eq!(scan.counts.strings_todo, 1);
        assert_eq!(scan.counts.keys_done, 0);
        assert_eq!(scan.counts.keys_write, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_scan_patches_in_place_and_preserves_other_snbt() {
        let dir = temp_dir("legacy");
        write_file(
            &dir.join("chapters/start.snbt"),
            "// header comment\n{\n\tid: \"ABC\"\n\tfilename: \"start\"\n\ttitle: \"{pack.chapter.start}\"\n\tsubtitle: [\"Chapter subtitle\"]\n\tquests: [\n\t\t{\n\t\t\tid: \"Q1\"\n\t\t\tdescription: [\n\t\t\t\t\"Hello &6traveler&r,\"\n\t\t\t\t\"\"\n\t\t\t\t\"{pack.quest.q1.desc}\"\n\t\t\t]\n\t\t\ttasks: [{ id: \"T1\", title: \"Find the altar\", type: \"checkmark\" }]\n\t\t\trewards: [{ id: \"R1\", type: \"xp\", xp: 10 }]\n\t\t\tx: -1.5d\n\t\t}\n\t]\n}\n",
        );
        write_file(
            &dir.join("chapter_groups.snbt"),
            "{\n\tchapter_groups: [\n\t\t{ id: \"G1\", title: \"{pack.group.one}\" }\n\t]\n}\n",
        );
        write_file(
            &dir.join("data.snbt"),
            "{\n\ttitle: \"My Pack\"\n\tlock_message: \"\"\n\ticon: { id: \"minecraft:book\", title: \"Not UI text\" }\n}\n",
        );
        let cache = Cache::for_tests("quests-legacy");
        let first = scan(&dir, Some(&cache));
        assert_eq!(first.mode, QuestMode::Legacy);
        // Поля: subtitle, desc, task title, data.title = 4 (id/ключи в фигурных скобках и icon не считаем).
        assert_eq!(first.counts.keys, 4);
        assert_eq!(first.counts.strings, 4);
        assert_eq!(first.counts.strings_todo, 4);
        assert_eq!(first.counts.keys_write, 4);

        let mut cache = Cache::for_tests("quests-legacy");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let map = HashMap::from([
            ("Chapter subtitle", "Подзаголовок главы"),
            ("Hello &6traveler&r,", "Привет, &6путник&r,"),
            ("Find the altar", "Найди алтарь"),
            ("My Pack", "Моя сборка"),
        ]);
        let mut translate = map_translator(map);
        let result = translate_dir_with(
            &dir,
            20,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.mode, QuestMode::Legacy);
        assert_eq!(result.keys, 4);
        assert_eq!(result.strings, 4);
        assert!(result.misses.is_empty(), "{:?}", result.misses);

        let chapter = std::fs::read_to_string(dir.join("chapters/start.snbt")).unwrap();
        assert!(chapter.contains("// header comment"));
        assert!(chapter.contains("\ttitle: \"{pack.chapter.start}\"\n"));
        assert!(chapter.contains("subtitle: [\"Подзаголовок главы\"]"));
        assert!(chapter.contains("\"Привет, &6путник&r,\""));
        assert!(chapter.contains("\"\""));
        assert!(chapter.contains("\"{pack.quest.q1.desc}\""));
        assert!(chapter.contains("title: \"Найди алтарь\""));
        assert!(chapter.contains("x: -1.5d"));
        assert!(dir.join("chapters/start.snbt.mcmod-ru.bak").exists());
        let data = std::fs::read_to_string(dir.join("data.snbt")).unwrap();
        assert!(data.contains("title: \"Моя сборка\""));
        assert!(data.contains("title: \"Not UI text\""));
        assert!(dir.join("data.snbt.mcmod-ru.bak").exists());

        // После правки сканер видит те же 4 поля по бэкапу, но всё уже
        // переведено и переписывать нечего.
        let rescanned = scan(&dir, Some(&cache));
        assert_eq!(rescanned.mode, QuestMode::Legacy);
        assert_eq!(rescanned.counts.keys, 4);
        assert_eq!(rescanned.counts.keys_done, 4);
        assert_eq!(rescanned.counts.strings, 4);
        assert_eq!(rescanned.counts.strings_todo, 0);
        assert_eq!(rescanned.counts.keys_write, 0);

        // Повторный запуск без кэша ничего не переводит и не трогает файлы.
        let mut cache2 = Cache::for_tests("quests-legacy");
        let mut called = false;
        let mut fail_if_called = |_: &[String], _: Option<&str>| -> Vec<Result<String, Miss>> {
            called = true;
            Vec::new()
        };
        let result = translate_dir_with(
            &dir,
            20,
            &mut fail_if_called,
            &mut cache2,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap();
        assert!(!called, "переводить нечего — модель звать нельзя");
        assert!(result.is_none() || result.as_ref().is_some_and(|r| r.keys == 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_sources_covers_modern_and_skips_non_text() {
        let dir = temp_dir("modern-sources");
        write_file(&dir.join("lang/en_us.snbt"), en_quests());
        let sources = collect_sources(&dir);
        assert!(sources.contains(&"Getting Started".to_string()));
        assert!(sources.contains(&"&7Holystone&r Sword".to_string()));
        assert!(!sources.iter().any(|source| source.starts_with("{image:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_cached_or_existing_translation_is_not_trusted() {
        assert!(quest_translation_valid("Hello there", "Привет, странник"));
        // Потерян литеральный \n.
        assert!(!quest_translation_valid(
            "Line one \\nLine two",
            "Строка один Строка два"
        ));
        // Потерян код формата &7.
        assert!(!quest_translation_valid("&7Sword&r", "&7Меч из камня"));
        // Непереведённая английская строка не считается переводом.
        assert!(!quest_translation_valid(
            "Tools and Weapons",
            "Tools and Weapons"
        ));
        assert!(quest_needs_translation("Tools and Weapons"));
        assert!(!quest_needs_translation("Уже переведено"));
        assert!(!quest_needs_translation("{pack.quest.foo}"));
        assert!(!quest_needs_translation("&7&l"));
        assert!(!quest_needs_translation("minecraft:diamond_sword"));
    }
}
