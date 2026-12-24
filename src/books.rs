//! Перевод книг Patchouli: страницы `en_us` из jar -> `ru_ru` в общем ресурспаке.
//!
//! В jar страницы лежат в `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json`.
//! Ресурспак с тем же путём, но `ru_ru` вместо `en_us`, перекрывает английскую
//! страницу. `book.json` лежит в `data/` и ресурспаком не перекрывается.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::Result;
use serde_json::Value;

use crate::model::{LogLevel, LogLine, ModEntry, Phase, Progress};
use crate::providers::Translator;
use crate::settings::Settings;
use crate::text::{has_cyrillic, needs_translation, strip_tokens};
use crate::translate::{Cache, Event, Miss, make_batches, miss_label, request_many, short};

/// Ключи, значения которых переводятся на любой глубине JSON.
const WHITELIST: &[&str] = &[
    "name",
    "description",
    "title",
    "text",
    "extra_text",
    "link_text",
    "subtitle",
    "landing_text",
];

/// Ключи, чьи поддеревья не обходим вовсе: там служебные данные, id, рецепты,
/// макросы и т.п. `*_color` отсекается отдельно.
const SKIP_SUBTREES: &[&str] = &[
    "macros",
    "icon",
    "flag",
    "category",
    "type",
    "item",
    "recipe",
    "recipe2",
    "entity",
    "images",
    "url",
    "advancement",
    "trigger",
    "entries",
    "multiblock",
    "anchor",
    "sortnum",
    "x",
    "y",
    "priority",
    "secret",
    "turnin",
    "book_texture",
    "model",
    "creative_tab",
    "use_blocky_font",
    "show_progress",
    "use_resource_pack",
    "i18n",
];

const MAX_PAGE_BYTES: u64 = 8 * 1024 * 1024;
const BOOK_CHAR_BUDGET: usize = 4200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BookCounts {
    /// Страниц с переводимыми строками.
    pub pages: usize,
    /// Переводимых строк в этих страницах.
    pub strings: usize,
    /// Страниц, которые нужно перевести (нет ru_ru и книга включена).
    pub todo: usize,
}

#[derive(Debug, Default)]
pub struct BookTranslation {
    pub files: Vec<(String, Vec<u8>)>,
    pub pages: usize,
    pub strings: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PageRef {
    /// Путь к английской странице внутри jar.
    source: String,
    /// Путь к русской странице внутри ресурспака.
    target: String,
    ns: String,
    book: String,
}

fn valid_component(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.contains('\\')
        && !part.contains(':')
        && !part.chars().any(char::is_control)
}

/// Разбирает `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json`.
fn parse_page_path(name: &str) -> Option<PageRef> {
    let parts: Vec<&str> = name.split('/').collect();
    if parts.len() < 6
        || parts[0] != "assets"
        || parts[2] != "patchouli_books"
        || parts[4] != "en_us"
    {
        return None;
    }
    let ns = parts[1];
    let book = parts[3];
    let rel_parts = &parts[5..];
    if !valid_component(ns)
        || !valid_component(book)
        || rel_parts.iter().any(|part| !valid_component(part))
    {
        return None;
    }
    let rel = rel_parts.join("/");
    if !rel.ends_with(".json") || rel.len() <= ".json".len() {
        return None;
    }
    Some(PageRef {
        source: name.to_string(),
        target: format!("assets/{ns}/patchouli_books/{book}/ru_ru/{rel}"),
        ns: ns.to_string(),
        book: book.to_string(),
    })
}

fn book_config_path(ns: &str, book: &str) -> String {
    format!("data/{ns}/patchouli_books/{book}/book.json")
}

fn read_entry_bytes<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    max: u64,
) -> Option<Vec<u8>> {
    let file = archive.by_name(name).ok()?;
    if file.size() > max {
        return None;
    }
    let mut bytes = Vec::with_capacity(file.size() as usize);
    file.take(max + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max {
        return None;
    }
    Some(bytes)
}

fn read_json<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str) -> Option<Value> {
    let bytes = read_entry_bytes(archive, name, MAX_PAGE_BYTES)?;
    serde_json::from_slice(&bytes).ok()
}

/// Собирает страницы, которые можно переводить: без готовой ru_ru-версии и
/// не отключённые через `"use_resource_pack": false` в `data/.../book.json`.
fn list_pages<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Vec<PageRef> {
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|name| name.ok().map(|name| name.to_string()))
        .collect();
    let name_set: HashSet<&str> = names.iter().map(String::as_str).collect();

    let mut pages = Vec::new();
    let mut books: HashSet<(String, String)> = HashSet::new();
    for name in &names {
        if let Some(page) = parse_page_path(name) {
            books.insert((page.ns.clone(), page.book.clone()));
            pages.push(page);
        }
    }

    let mut disabled: HashSet<(String, String)> = HashSet::new();
    for (ns, book) in &books {
        let config = book_config_path(ns, book);
        if !name_set.contains(config.as_str()) {
            continue;
        }
        if read_json(archive, &config)
            .and_then(|value| value.get("use_resource_pack").and_then(Value::as_bool))
            == Some(false)
        {
            disabled.insert((ns.clone(), book.clone()));
        }
    }

    pages.retain(|page| {
        !disabled.contains(&(page.ns.clone(), page.book.clone()))
            && !name_set.contains(page.target.as_str())
    });
    pages
}

fn skip_subtree(key: &str) -> bool {
    SKIP_SUBTREES.contains(&key) || key.ends_with("_color")
}

/// Строка книги требует перевода: не пустая, с латиницей, без кириллицы,
/// и не похожа на id/lang-ключ (без пробелов с `:` или `.`).
/// Кириллица внутри токенов `$(...)` (русские имена макросов) не считается —
/// английский текст с таким макросом всё ещё нужно переводить.
fn book_needs_translation(text: &str) -> bool {
    if text.trim().is_empty() || has_cyrillic(&strip_tokens(text)) {
        return false;
    }
    if !needs_translation(text, true) {
        return false;
    }
    let has_space = text.chars().any(char::is_whitespace);
    if !has_space && (text.contains(':') || text.contains('.')) {
        return false;
    }
    true
}

fn collect_value(value: &Value, f: &mut impl FnMut(&str)) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if WHITELIST.contains(&key.as_str()) {
                    if let Value::String(text) = child {
                        if book_needs_translation(text) {
                            f(text);
                        }
                        continue;
                    }
                }
                if skip_subtree(key) {
                    continue;
                }
                collect_value(child, f);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_value(item, f);
            }
        }
        _ => {}
    }
}

/// Уникальные переводимые строки страницы в порядке появления.
fn collect_page_sources(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_value(value, &mut |text| {
        if seen.insert(text.to_string()) {
            out.push(text.to_string());
        }
    });
    out
}

/// Подставляет переводы в значения из белого списка. Возвращает число
/// реально изменённых строк.
fn apply_translations(value: &mut Value, translations: &BTreeMap<String, String>) -> usize {
    match value {
        Value::Object(map) => {
            let mut changed = 0;
            for (key, child) in map.iter_mut() {
                if WHITELIST.contains(&key.as_str()) {
                    if let Value::String(text) = child {
                        if book_needs_translation(text) {
                            if let Some(replacement) = translations.get(text.as_str()) {
                                if replacement != text {
                                    *text = replacement.clone();
                                    changed += 1;
                                }
                            }
                        }
                        continue;
                    }
                }
                if skip_subtree(key) {
                    continue;
                }
                changed += apply_translations(child, translations);
            }
            changed
        }
        Value::Array(items) => items
            .iter_mut()
            .map(|item| apply_translations(item, translations))
            .sum(),
        _ => 0,
    }
}

fn newline_count(text: &str) -> usize {
    text.matches('\n').count()
}

fn log_at(tx: &Sender<Event>, level: LogLevel, message: impl Into<String>) {
    let _ = tx.send(Event::Log(LogLine::new(level, message)));
}

/// Считает страницы и строки книг в jar (без чтения и разбора всех данных
/// заранее). Используется при сканировании.
pub fn scan<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> BookCounts {
    let pages = list_pages(archive);
    let mut counts = BookCounts::default();
    for page in &pages {
        let Some(value) = read_json(archive, &page.source) else {
            continue;
        };
        let strings = collect_page_sources(&value).len();
        if strings == 0 {
            continue;
        }
        counts.pages += 1;
        counts.todo += 1;
        counts.strings += strings;
    }
    counts
}

/// Исходные строки книг выбранных модов — чтобы чистка кэша не удалила их ключи.
pub fn collect_sources(mods: &[ModEntry]) -> Vec<String> {
    let mut out = Vec::new();
    for m in mods {
        if !m.selected || m.error.is_some() || m.book_pages == 0 {
            continue;
        }
        let Ok(file) = std::fs::File::open(&m.source_path) else {
            continue;
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            continue;
        };
        for page in list_pages(&mut archive) {
            let Some(value) = read_json(&mut archive, &page.source) else {
                continue;
            };
            out.extend(collect_page_sources(&value));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Переводит страницы книг выбранных модов и возвращает файлы для ресурспака
/// (`(путь_в_паке, байты)`). `Ok(None)` — отмена пользователем.
pub fn translate_selected(
    mods: &[ModEntry],
    settings: &Settings,
    translator: &Translator,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<BookTranslation>> {
    let mut translate = |texts: &[String]| request_many(translator, texts, None, true, tx);
    translate_with(mods, settings, &mut translate, cache, tx, cancel, progress)
}

/// Та же логика, но с подменяемой функцией перевода батча — для тестов без сети.
fn translate_with(
    mods: &[ModEntry],
    settings: &Settings,
    translate: &mut dyn FnMut(&[String]) -> Vec<Result<String, Miss>>,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<BookTranslation>> {
    let mut total_pages = 0usize;
    let mut total_strings = 0usize;
    for m in mods {
        if m.selected && m.error.is_none() && m.book_pages > 0 {
            total_pages += m.book_pages;
            total_strings += m.book_strings;
        }
    }
    log_at(
        tx,
        LogLevel::Info,
        format!("Книги Patchouli: страниц {total_pages} · строк {total_strings}"),
    );

    progress.total = total_pages;
    progress.done = 0;
    progress.batch_index = 0;
    progress.batch_total = total_pages;
    progress.batch_size = 0;
    progress.phase = Phase::Books;
    progress.phase_started = Some(std::time::Instant::now());
    progress.phase_deadline = None;
    // Если до книг уже переводились строки интерфейса, общее время прогона
    // считается от их старта — не обнуляем его.
    if progress.started.is_none() {
        progress.started = Some(std::time::Instant::now());
    }
    progress.model = settings.model().to_string();
    progress.label = "подготовка книг".to_string();
    progress.translated_now = 0;
    progress.retries = 0;
    progress.recovered = 0;
    progress.lost = 0;
    progress.skipped = 0;
    progress.cache_hits = 0;
    progress.library_hits = 0;
    let _ = tx.send(Event::Progress(progress.clone()));

    let mut result = BookTranslation::default();
    let mut pack_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut processed_pages = 0usize;
    let mut failed_strings = 0usize;

    for m in mods {
        if !m.selected || m.error.is_some() || m.book_pages == 0 {
            continue;
        }
        let file = match std::fs::File::open(&m.source_path) {
            Ok(file) => file,
            Err(err) => {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!("Книги {}: не удалось открыть jar: {err}", m.name),
                );
                continue;
            }
        };
        let mut archive = match zip::ZipArchive::new(file) {
            Ok(archive) => archive,
            Err(err) => {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!("Книги {}: некорректный jar: {err}", m.name),
                );
                continue;
            }
        };
        let pages = list_pages(&mut archive);
        for page in pages {
            if cancel.load(Ordering::Relaxed) {
                cache.flush();
                return Ok(None);
            }
            let Some(mut value) = read_json(&mut archive, &page.source) else {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!(
                        "Книга {}: пропущена — не удалось прочитать JSON",
                        page.source
                    ),
                );
                continue;
            };
            let sources = collect_page_sources(&value);
            if sources.is_empty() {
                continue;
            }
            processed_pages += 1;
            if progress.total < processed_pages {
                progress.total = processed_pages;
                progress.batch_total = processed_pages;
            }
            progress.batch_index = processed_pages;
            progress.batch_size = sources.len();
            progress.done = processed_pages.saturating_sub(1);
            progress.label = short(&page.target);
            let _ = tx.send(Event::Progress(progress.clone()));

            let mut resolved: BTreeMap<String, String> = BTreeMap::new();
            let mut pending: Vec<String> = Vec::new();
            let mut cache_hits = 0usize;
            for source in &sources {
                let cached = cache
                    .get_valid(source)
                    .filter(|hit| newline_count(source) == newline_count(hit))
                    .cloned();
                if let Some(hit) = cached {
                    resolved.insert(source.clone(), hit);
                    cache_hits += 1;
                } else {
                    pending.push(source.clone());
                }
            }

            let mut model_hits = 0usize;
            let mut page_failed = 0usize;
            if !pending.is_empty() {
                let batches = make_batches(&pending, settings.batch_size.max(1), BOOK_CHAR_BUDGET);
                for batch in batches {
                    if cancel.load(Ordering::Relaxed) {
                        cache.flush();
                        return Ok(None);
                    }
                    let texts: Vec<String> =
                        batch.iter().map(|&index| pending[index].clone()).collect();
                    let outcomes = translate(&texts);
                    let all_absent = outcomes
                        .iter()
                        .all(|outcome| matches!(outcome, Err(Miss::Absent)));
                    if all_absent {
                        page_failed += texts.len();
                        failed_strings += texts.len();
                        log_at(
                            tx,
                            LogLevel::Warn,
                            format!(
                                "Книга {}: батч из {} строк не переведён (нет ответа модели)",
                                page.target,
                                texts.len()
                            ),
                        );
                        continue;
                    }
                    for (text, outcome) in texts.into_iter().zip(outcomes) {
                        match outcome {
                            Ok(value) => {
                                cache.put(&text, &value);
                                resolved.insert(text, value);
                                model_hits += 1;
                            }
                            Err(kind) => {
                                page_failed += 1;
                                failed_strings += 1;
                                log_at(
                                    tx,
                                    LogLevel::Warn,
                                    format!(
                                        "Книга {}: строка без перевода ({}): {}",
                                        page.target,
                                        miss_label(kind),
                                        short(&text)
                                    ),
                                );
                            }
                        }
                    }
                }
            }

            let changed = apply_translations(&mut value, &resolved);
            if changed > 0 {
                match serde_json::to_vec_pretty(&value) {
                    Ok(mut bytes) => {
                        bytes.push(b'\n');
                        let replaced = pack_files.insert(page.target.clone(), bytes).is_some();
                        if !replaced {
                            result.pages += 1;
                        }
                        result.strings += changed;
                    }
                    Err(err) => log_at(
                        tx,
                        LogLevel::Error,
                        format!("Книга {}: не удалось собрать JSON: {err}", page.target),
                    ),
                }
            }

            let failed_note = if page_failed > 0 {
                format!(" · без перевода {page_failed}")
            } else {
                String::new()
            };
            log_at(
                tx,
                LogLevel::Model,
                format!(
                    "Книга {}/{} · {}: {} строк (кэш {}, модель {}{})",
                    processed_pages,
                    progress.total.max(processed_pages),
                    short(&page.target),
                    changed,
                    cache_hits,
                    model_hits,
                    failed_note
                ),
            );
            progress.done = processed_pages;
            let _ = tx.send(Event::Progress(progress.clone()));

            if processed_pages % 5 == 0 {
                cache.flush();
                let _ = progress.save();
            }
        }
    }

    cache.flush();
    progress.done = progress.total.max(processed_pages);
    progress.batch_index = progress.batch_total.max(progress.done);
    progress.label = "книги готовы".to_string();
    let _ = tx.send(Event::Progress(progress.clone()));
    progress.save().ok();

    if failed_strings > 0 {
        log_at(
            tx,
            LogLevel::Warn,
            format!("Книги Patchouli: осталось без перевода {failed_strings} строк"),
        );
    }
    result.files = pack_files.into_iter().collect();
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_changes_only_text_fields() {
        let original = serde_json::json!({
            "name": "Ruby",
            "description": "A shiny gem.",
            "icon": "minecraft:emerald",
            "flag": "secret",
            "pages": [
                { "type": "patchouli:text", "title": "About rubies", "text": "Hello there" }
            ]
        });
        let mut value = original.clone();
        let sources = collect_page_sources(&value);
        // serde_json::Map без preserve_order обходит ключи по алфавиту.
        assert_eq!(
            sources,
            vec![
                "A shiny gem.".to_string(),
                "Ruby".to_string(),
                "Hello there".to_string(),
                "About rubies".to_string()
            ]
        );
        let translations: BTreeMap<String, String> = [
            ("Ruby", "Рубин"),
            ("A shiny gem.", "Блестящий самоцвет."),
            ("About rubies", "О рубинах"),
            ("Hello there", "Привет"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(apply_translations(&mut value, &translations), 4);
        assert_eq!(value["name"], "Рубин");
        assert_eq!(value["description"], "Блестящий самоцвет.");
        assert_eq!(value["icon"], original["icon"]);
        assert_eq!(value["flag"], original["flag"]);
        assert_eq!(value["pages"][0]["type"], "patchouli:text");
        assert_eq!(value["pages"][0]["text"], "Привет");
    }

    #[test]
    fn ids_and_lang_keys_are_not_queued() {
        let value = serde_json::json!({
            "name": "book.apotheosis.name",
            "description": "patchouli:text",
            "title": "apotheosis:adventure",
            "text": "Уже русская строка",
            "extra_text": "   ",
            "landing_text": "Welcome to the book"
        });
        assert_eq!(collect_page_sources(&value), vec!["Welcome to the book"]);
    }

    #[test]
    fn cyrillic_inside_macro_token_does_not_skip_english_prose() {
        assert!(book_needs_translation("Use $(кванты) wisely"));
        assert!(!book_needs_translation("$(кванты)"));
        assert!(!book_needs_translation("Уже русская строка"));
        assert!(!book_needs_translation("apotheosis:adventure"));
    }

    #[test]
    fn macros_subtree_is_untouched() {
        let mut value = serde_json::json!({
            "macros": {
                "name": "Should stay English",
                "text": "Also stay"
            },
            "text": "Real text"
        });
        let sources = collect_page_sources(&value);
        assert_eq!(sources, vec!["Real text"]);
        let translations = BTreeMap::from([
            ("Should stay English".to_string(), "Нельзя".to_string()),
            ("Real text".to_string(), "Настоящий текст".to_string()),
        ]);
        assert_eq!(apply_translations(&mut value, &translations), 1);
        assert_eq!(value["macros"]["name"], "Should stay English");
        assert_eq!(value["text"], "Настоящий текст");
    }

    #[test]
    fn page_paths_are_validated() {
        assert_eq!(
            parse_page_path("assets/demo/patchouli_books/demo/en_us/categories/x.json")
                .unwrap()
                .target,
            "assets/demo/patchouli_books/demo/ru_ru/categories/x.json"
        );
        assert!(
            parse_page_path("assets/demo/patchouli_books/demo/en_us/../../evil.json").is_none()
        );
        assert!(parse_page_path("assets/demo/patchouli_books/demo/en_us/page.txt").is_none());
        assert!(parse_page_path("assets/demo/lang/en_us.json").is_none());
    }

    use std::io::{Read, Write};
    use std::sync::mpsc;

    use crate::pack;

    const PAGE_X: &str = r#"{
        "name": "Ruby",
        "description": "A shiny gem.",
        "icon": "minecraft:emerald",
        "flag": "secret"
    }"#;

    const PAGE_TEXT: &str = r#"{
        "name": "Page name",
        "icon": "minecraft:book",
        "pages": [
            {
                "type": "patchouli:text",
                "title": "About rubies",
                "text": "First line.\nSecond line with $(p)break."
            }
        ]
    }"#;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mcmod-books-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_jar(path: &std::path::Path, entries: &[(&str, &str)]) {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, text) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn read_zip_json(path: &std::path::Path, name: &str) -> Option<Value> {
        let file = std::fs::File::open(path).ok()?;
        let mut archive = zip::ZipArchive::new(file).ok()?;
        let mut entry = archive.by_name(name).ok()?;
        let mut text = String::new();
        entry.read_to_string(&mut text).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn demo_jar(dir: &std::path::Path) -> std::path::PathBuf {
        let jar = dir.join("demo.jar");
        write_jar(
            &jar,
            &[
                (
                    "assets/demo/patchouli_books/demo/en_us/categories/x.json",
                    PAGE_X,
                ),
                (
                    "assets/demo/patchouli_books/demo/en_us/entries/page.json",
                    PAGE_TEXT,
                ),
                (
                    "assets/demo/patchouli_books/demo/en_us/categories/keep.json",
                    r#"{"name": "Keep English", "text": "Human made"}"#,
                ),
                (
                    "assets/demo/patchouli_books/demo/ru_ru/categories/keep.json",
                    r#"{"name": "Ручной перевод"}"#,
                ),
                (
                    "data/demo/patchouli_books/off/book.json",
                    r#"{"use_resource_pack": false, "name": "Off"}"#,
                ),
                (
                    "assets/demo/patchouli_books/off/en_us/categories/off.json",
                    r#"{"name": "Disabled page"}"#,
                ),
            ],
        );
        jar
    }

    #[test]
    fn fake_jar_is_scanned_and_packed() {
        let dir = temp_dir("pipeline");
        let jar = demo_jar(&dir);
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(&mut archive);
        // keep.json уже имеет ru_ru в jar, off — use_resource_pack: false.
        assert_eq!(counts.pages, 2);
        assert_eq!(counts.todo, 2);
        assert_eq!(counts.strings, 5);
        drop(archive);

        let mut entry = ModEntry::new(jar.clone());
        entry.name = "Demo".to_string();
        entry.mod_id = "demo".to_string();
        entry.book_pages = counts.pages;
        entry.book_strings = counts.strings;
        entry.book_todo = counts.todo;
        entry.selected = true;

        let map: BTreeMap<&str, &str> = BTreeMap::from([
            ("Ruby", "Рубин"),
            ("A shiny gem.", "Блестящий самоцвет."),
            ("Page name", "Имя страницы"),
            ("About rubies", "О рубинах"),
            (
                "First line.\nSecond line with $(p)break.",
                "Первая строка.\nВторая строка с $(p)переносом.",
            ),
        ]);
        let mut translate = |texts: &[String]| -> Vec<Result<String, Miss>> {
            texts
                .iter()
                .map(|text| {
                    map.get(text.as_str())
                        .map(|value| value.to_string())
                        .ok_or(Miss::Untranslated)
                })
                .collect()
        };

        let settings = Settings::default();
        let mut cache = Cache::for_tests("pipeline");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry],
            &settings,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.pages, 2);
        assert_eq!(result.strings, 5);
        let names: Vec<&str> = result.files.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"assets/demo/patchouli_books/demo/ru_ru/categories/x.json"));
        assert!(names.contains(&"assets/demo/patchouli_books/demo/ru_ru/entries/page.json"));
        assert!(
            !names
                .iter()
                .any(|name| name.contains("keep") || name.contains("off"))
        );
        // Кэш общий с lang: строки книги доступны по исходнику.
        assert_eq!(cache.get("Ruby").map(String::as_str), Some("Рубин"));

        // Собираем пак: pack.mcmeta + страницы книг.
        let pack_path = pack::write_pack_skeleton(&dir, "Demo", 15, "тест").unwrap();
        let written = pack::append_entries(&pack_path, &result.files).unwrap();
        assert_eq!(written, pack_path);
        let meta = read_zip_json(&pack_path, "pack.mcmeta").unwrap();
        assert_eq!(meta["pack"]["pack_format"], 15);
        let x = read_zip_json(
            &pack_path,
            "assets/demo/patchouli_books/demo/ru_ru/categories/x.json",
        )
        .unwrap();
        assert_eq!(x["name"], "Рубин");
        assert_eq!(x["description"], "Блестящий самоцвет.");
        assert_eq!(x["icon"], "minecraft:emerald");
        assert_eq!(x["flag"], "secret");
        let page = read_zip_json(
            &pack_path,
            "assets/demo/patchouli_books/demo/ru_ru/entries/page.json",
        )
        .unwrap();
        assert_eq!(page["name"], "Имя страницы");
        assert_eq!(page["icon"], "minecraft:book");
        assert_eq!(page["pages"][0]["type"], "patchouli:text");
        assert_eq!(page["pages"][0]["title"], "О рубинах");
        assert_eq!(
            page["pages"][0]["text"],
            "Первая строка.\nВторая строка с $(p)переносом."
        );
        // Человеческий ru_ru из jar и отключённая книга в пак не попали.
        assert!(
            read_zip_json(
                &pack_path,
                "assets/demo/patchouli_books/demo/ru_ru/categories/keep.json"
            )
            .is_none()
        );
        assert!(
            read_zip_json(
                &pack_path,
                "assets/demo/patchouli_books/off/ru_ru/categories/off.json"
            )
            .is_none()
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "mcmod-books-test-{}-pipeline.json",
            std::process::id()
        )));
    }

    #[test]
    fn cache_hit_skips_model_call() {
        let dir = temp_dir("cache");
        let jar = dir.join("cache.jar");
        write_jar(
            &jar,
            &[(
                "assets/demo/patchouli_books/demo/en_us/categories/x.json",
                r#"{"name": "Ruby"}"#,
            )],
        );
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(&mut archive);
        drop(archive);
        assert_eq!(counts.pages, 1);
        assert_eq!(counts.strings, 1);

        let mut entry = ModEntry::new(jar);
        entry.book_pages = 1;
        entry.book_strings = 1;
        entry.book_todo = 1;

        let mut cache = Cache::for_tests("cache");
        cache.put("Ruby", "Рубин");
        let mut calls = 0usize;
        let mut translate = |texts: &[String]| -> Vec<Result<String, Miss>> {
            calls += texts.len();
            vec![Err(Miss::Absent); texts.len()]
        };
        let settings = Settings::default();
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry],
            &settings,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(calls, 0);
        assert_eq!(result.pages, 1);
        assert_eq!(result.strings, 1);
        let value: Value = serde_json::from_slice(&result.files[0].1).unwrap();
        assert_eq!(value["name"], "Рубин");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "mcmod-books-test-{}-cache.json",
            std::process::id()
        )));
    }
}
