//! Перевод книг Patchouli: страницы `en_us` из jar -> `ru_ru` в общем ресурспаке.
//!
//! В jar страницы лежат в `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json`.
//! Ресурспак с тем же путём, но `ru_ru` вместо `en_us`, перекрывает английскую
//! страницу. `book.json` лежит в `data/` и ресурспаком не перекрывается.
//!
//! Часть книг (Ars Nouveau, Botania, Mystical Agriculture) хранит текст не в
//! JSON-страницах, а в lang-ключах: такие страницы переводятся lang-пайплайном,
//! а здесь только оценивается их готовность по покрытию ключей.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::model::{LogLevel, LogLine, ModEntry, Phase, Progress};
use crate::packsource::PackBookPages;
use crate::providers::{Translator, translation_valid};
use crate::settings::Settings;
use crate::text::{has_cyrillic, needs_translation, strip_tokens};
use crate::translate::{
    Cache, Event, Miss, batch_char_budget, make_batches, miss_label, request_many, short,
};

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
    "heading",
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
/// Сколько раз отдельная строка книги повторяется после ошибки judge.
const BOOK_RETRY_ATTEMPTS: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BookCounts {
    /// Всего книг Patchouli (без шаблонов и отключённых книг).
    pub books: usize,
    /// Книг, переведённых полностью.
    pub books_done: usize,
    /// Страниц с переводимыми строками.
    pub pages: usize,
    /// Страниц, перевод которых уже готов (ru_ru в jar/паке или кэш).
    pub pages_done: usize,
    /// Страниц, которые ещё нужно перевести.
    pub pages_todo: usize,
    /// Страниц, которые нужно записать или обновить в ресурспаке.
    pub pages_write: usize,
    /// Переводимых строк в этих страницах.
    pub strings: usize,
    /// Строк, которые ещё нужно перевести.
    pub strings_todo: usize,
}

/// Языковые данные namespace для оценки книг с lang-ключами (i18n).
#[derive(Clone, Debug, Default)]
pub struct BookLangInfo {
    /// Английские значения ключей из `en_us` jar.
    pub entries: BTreeMap<String, String>,
    /// Ключи, которые уже переведены или не требуют перевода.
    pub covered: HashSet<String>,
}

pub type BookLangMap = BTreeMap<String, BookLangInfo>;

/// Что нужно для подсчёта готовности книг при сканировании.
pub struct ScanContext<'a> {
    /// `ru_ru`-страницы выбранного ресурспака (путь -> JSON).
    pub pack_books: &'a PackBookPages,
    /// Кэш переводов (для проверки, что строка уже переведена).
    pub cache: Option<&'a Cache>,
    /// Покрытие lang-ключей (для книг, которые берут текст из `lang`).
    pub lang: &'a BookLangMap,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct BookMissEntry {
    pub mod_name: String,
    pub page: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct BookTranslation {
    pub files: Vec<(String, Vec<u8>)>,
    pub pages: usize,
    pub strings: usize,
    pub misses: Vec<BookMissEntry>,
}

/// Переносит итоги сканирования книг в `ModEntry`.
pub fn apply_counts(entry: &mut ModEntry, counts: &BookCounts) {
    entry.book_total = counts.books;
    entry.book_done = counts.books_done;
    entry.book_pages = counts.pages;
    entry.book_pages_done = counts.pages_done;
    entry.book_strings = counts.strings;
    entry.book_strings_todo = counts.strings_todo;
    entry.book_todo = counts.pages_todo;
    entry.book_pages_write = counts.pages_write;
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
/// Шаблоны `templates/` — не страницы книги, их не трогаем.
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
    if rel_parts[0].eq_ignore_ascii_case("templates") {
        return None;
    }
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

/// Все `en_us`-страницы включённых книг jar: без `templates/` и без книг
/// с `"use_resource_pack": false` в `data/.../book.json`. Уже существующие
/// `ru_ru`-страницы не отсеиваются — по ним считается готовность.
fn enabled_pages<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Vec<PageRef> {
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|name| name.ok().map(|name| name.to_string()))
        .collect();
    let name_set: HashSet<&str> = names.iter().map(String::as_str).collect();

    let mut pages = Vec::new();
    let mut books: BTreeSet<(String, String)> = BTreeSet::new();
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

    pages.retain(|page| !disabled.contains(&(page.ns.clone(), page.book.clone())));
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
    let trimmed = text.trim();
    if trimmed.is_empty() || has_cyrillic(&strip_tokens(trimmed)) {
        return false;
    }
    // Плейсхолдеры шаблонов Patchouli: `#text`, `#heading`, `#footer` и т.п.
    if trimmed.starts_with('#') && !trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    if !needs_translation(trimmed, true) {
        return false;
    }
    let has_space = trimmed.chars().any(char::is_whitespace);
    if !has_space && (trimmed.contains(':') || trimmed.contains('.')) {
        return false;
    }
    true
}

/// Похоже ли значение на lang-ключ (`botania.page.pureDaisy0`) или id.
fn looks_like_lang_key(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.chars().any(char::is_whitespace)
        || has_cyrillic(trimmed)
        || trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || !trimmed.chars().any(|c| c.is_ascii_alphabetic())
    {
        return false;
    }
    trimmed.contains('.') || trimmed.contains(':')
}

fn collect_value(value: &Value, f: &mut impl FnMut(&str)) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if WHITELIST.contains(&key.as_str()) {
                    if let Value::String(text) = child {
                        f(text);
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
        if book_needs_translation(text) && seen.insert(text.to_string()) {
            out.push(text.to_string());
        }
    });
    out
}

/// Переводимые литеральные строки и lang-ключи страницы.
fn collect_page(value: &Value) -> (Vec<String>, Vec<String>) {
    let mut sources = Vec::new();
    let mut seen_sources = HashSet::new();
    let mut keys = BTreeSet::new();
    collect_value(value, &mut |text| {
        if book_needs_translation(text) {
            if seen_sources.insert(text.to_string()) {
                sources.push(text.to_string());
            }
        } else if looks_like_lang_key(text) {
            keys.insert(text.to_string());
        }
    });
    (sources, keys.into_iter().collect())
}

fn newline_count(text: &str) -> usize {
    text.matches('\n').count()
}

/// Проверяет, что значение из `ru_ru`-страницы — полноценный перевод
/// исходника (не пустое, с теми же токенами, без обрыва, с тем же числом `\n`).
fn book_translation_valid(source: &str, translated: &str) -> bool {
    !translated.trim().is_empty()
        && newline_count(source) == newline_count(translated)
        && translation_valid(source, translated)
}

/// Достаёт переводы из `ru_ru`-страницы (jar или пака), сопоставляя структуру
/// с en-страницей. Невалидные значения не считаются переводом.
fn extract_page_translations(en: &Value, ru: &Value) -> BTreeMap<String, String> {
    fn walk(en: &Value, ru: &Value, out: &mut BTreeMap<String, String>) {
        match (en, ru) {
            (Value::Object(en_map), Value::Object(ru_map)) => {
                for (key, en_child) in en_map {
                    let Some(ru_child) = ru_map.get(key) else {
                        continue;
                    };
                    if WHITELIST.contains(&key.as_str()) {
                        if let (Value::String(source), Value::String(translated)) =
                            (en_child, ru_child)
                        {
                            if book_needs_translation(source)
                                && book_translation_valid(source, translated)
                            {
                                out.insert(source.clone(), translated.clone());
                            }
                            continue;
                        }
                    }
                    if skip_subtree(key) {
                        continue;
                    }
                    walk(en_child, ru_child, out);
                }
            }
            (Value::Array(en_items), Value::Array(ru_items)) => {
                for (en_item, ru_item) in en_items.iter().zip(ru_items) {
                    walk(en_item, ru_item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeMap::new();
    walk(en, ru, &mut out);
    out
}

fn cache_has_book_translation(cache: Option<&Cache>, source: &str) -> bool {
    cache
        .and_then(|cache| cache.get_valid(source))
        .is_some_and(|hit| newline_count(source) == newline_count(hit))
}

/// Покрыт ли lang-ключ переводом: `Some(true)` — да, `Some(false)` — нет,
/// `None` — ключа нет в en_us (не учитываем).
fn lang_key_covered(key: &str, book_ns: &str, lang: &BookLangMap) -> Option<bool> {
    let prefix = key.split('.').next().unwrap_or("");
    for ns in [book_ns, prefix] {
        if let Some(info) = lang.get(ns) {
            if info.entries.contains_key(key) {
                return Some(info.covered.contains(key));
            }
        }
    }
    for info in lang.values() {
        if info.entries.contains_key(key) {
            return Some(info.covered.contains(key));
        }
    }
    None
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

fn log_at(tx: &Sender<Event>, level: LogLevel, message: impl Into<String>) {
    let _ = tx.send(Event::Log(LogLine::new(level, message)));
}

/// Считает книги, страницы и строки книг Patchouli с учётом уже готовых
/// переводов: `ru_ru` в jar, страниц в выбранном ресурспаке, кэша строк и
/// lang-ключей (для книг, которые хранят текст в `lang`).
pub fn scan<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, ctx: &ScanContext) -> BookCounts {
    #[derive(Default)]
    struct BookState {
        pages_todo: usize,
        keys_todo: usize,
        broken: bool,
    }

    let pages = enabled_pages(archive);
    let mut counts = BookCounts::default();
    let mut books: BTreeMap<(String, String), BookState> = BTreeMap::new();
    for page in &pages {
        let state = books
            .entry((page.ns.clone(), page.book.clone()))
            .or_default();
        let Some(value) = read_json(archive, &page.source) else {
            state.broken = true;
            continue;
        };
        let (sources, keys) = collect_page(&value);
        for key in &keys {
            if lang_key_covered(key, &page.ns, ctx.lang) == Some(false) {
                state.keys_todo += 1;
            }
        }
        if sources.is_empty() {
            continue;
        }

        let jar = read_json(archive, &page.target)
            .map(|ru| extract_page_translations(&value, &ru))
            .unwrap_or_default();
        let pack_present = ctx.pack_books.contains_key(&page.target);
        let pack = ctx
            .pack_books
            .get(&page.target)
            .map(|ru| extract_page_translations(&value, ru))
            .unwrap_or_default();

        let mut todo = 0usize;
        let mut all_jar = true;
        let mut all_pack = true;
        for source in &sources {
            let in_jar = jar.contains_key(source);
            let in_pack = pack.contains_key(source);
            all_jar &= in_jar;
            all_pack &= in_pack;
            if !(in_jar || in_pack || cache_has_book_translation(ctx.cache, source)) {
                todo += 1;
            }
        }

        counts.pages += 1;
        counts.strings += sources.len();
        counts.strings_todo += todo;
        if todo == 0 {
            counts.pages_done += 1;
        } else {
            counts.pages_todo += 1;
            state.pages_todo += 1;
        }
        // Пак без этой страницы не мешает готовому jar-ru_ru. Если же страница
        // в паке есть, она перекрывает jar целиком — неполную нужно обновить.
        let needs_write = if pack_present { !all_pack } else { !all_jar };
        if needs_write {
            counts.pages_write += 1;
        }
    }

    for state in books.values() {
        counts.books += 1;
        if state.pages_todo == 0 && state.keys_todo == 0 && !state.broken {
            counts.books_done += 1;
        }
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
        for page in enabled_pages(&mut archive) {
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
    pack_books: &PackBookPages,
    settings: &Settings,
    translator: &Translator,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<BookTranslation>> {
    let mut translate =
        |texts: &[String], hint: Option<&str>| request_many(translator, texts, hint, true, tx);
    translate_with(
        mods,
        pack_books,
        settings,
        &mut translate,
        cache,
        tx,
        cancel,
        progress,
    )
}

pub(crate) type BatchTranslate<'a> =
    dyn FnMut(&[String], Option<&str>) -> Vec<Result<String, Miss>> + 'a;

/// Подсказка для индивидуального повтора строки по причине отказа.
fn retry_hint(reason: Miss) -> &'static str {
    match reason {
        Miss::Truncated => {
            "Предыдущий перевод оборван. Переведи строку целиком на русский язык, не сокращая конец."
        }
        Miss::LineBreaks => {
            "В переводе должно быть ровно столько же переносов строк (\\n), сколько в оригинале: сохрани все \\n и не добавляй лишних."
        }
        Miss::Broken => {
            "Сохрани все маркеры [[0]], [[1]] и т.п. без изменений: не теряй их, не меняй местами и не добавляй новых."
        }
        Miss::Untranslated => {
            "Строка осталась на английском. Переведи её на русский язык, не оставляй английский текст."
        }
        Miss::Absent => "Верни перевод для ключа 0 — не пропускай его в ответе.",
        Miss::Empty => "Перевод не должен быть пустым — напиши русский текст.",
    }
}

/// Индивидуальный повтор строки: до `BOOK_RETRY_ATTEMPTS` попыток с подсказкой
/// под причину отказа. Возвращает последний результат и итоговую причину.
pub(crate) fn translate_one(
    text: &str,
    first: Miss,
    translate: &mut BatchTranslate<'_>,
) -> std::result::Result<String, Miss> {
    let mut last = first;
    for _ in 0..BOOK_RETRY_ATTEMPTS {
        let hint = retry_hint(last);
        let outcomes = translate(&[text.to_string()], Some(hint));
        match outcomes.into_iter().next() {
            Some(Ok(value)) => return Ok(value),
            Some(Err(kind)) => last = kind,
            None => last = Miss::Absent,
        }
    }
    Err(last)
}

/// Та же логика, что `translate_selected`, но с подменяемой функцией перевода
/// батча (`(строки, подсказка) -> результаты`) — для тестов без сети.
fn translate_with(
    mods: &[ModEntry],
    pack_books: &PackBookPages,
    settings: &Settings,
    translate: &mut BatchTranslate<'_>,
    cache: &mut Cache,
    tx: &Sender<Event>,
    cancel: &AtomicBool,
    progress: &mut Progress,
) -> Result<Option<BookTranslation>> {
    let mut total_pages = 0usize;
    let mut total_strings = 0usize;
    for m in mods {
        if m.selected && m.error.is_none() && m.has_book_work() {
            total_pages += m.book_pages_write;
            total_strings += m.book_strings;
        }
    }
    log_at(
        tx,
        LogLevel::Info,
        format!("Книги Patchouli: страниц к работе {total_pages} · строк {total_strings}"),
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
        if !m.selected || m.error.is_some() || !m.has_book_work() {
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
        let pages = enabled_pages(&mut archive);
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
            let (sources, _keys) = collect_page(&value);
            if sources.is_empty() {
                continue;
            }

            let jar = read_json(&mut archive, &page.target)
                .map(|ru| extract_page_translations(&value, &ru))
                .unwrap_or_default();
            let pack_present = pack_books.contains_key(&page.target);
            let pack = pack_books
                .get(&page.target)
                .map(|ru| extract_page_translations(&value, ru))
                .unwrap_or_default();
            let all_jar = sources.iter().all(|source| jar.contains_key(source));
            let all_pack = sources.iter().all(|source| pack.contains_key(source));
            // Страница в паке перекрывает jar целиком: если она есть и неполна,
            // её нужно обновить, даже когда jar-ru_ru полон.
            let needs_write = if pack_present { !all_pack } else { !all_jar };
            if !needs_write {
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

            // Сначала jar-ru_ru, поверх него — правки из пака, затем кэш и модель.
            let mut resolved: BTreeMap<String, String> = BTreeMap::new();
            for source in &sources {
                if let Some(translated) = jar.get(source) {
                    resolved.insert(source.clone(), translated.clone());
                }
            }
            for source in &sources {
                if let Some(translated) = pack.get(source) {
                    resolved.insert(source.clone(), translated.clone());
                }
            }
            let mut pending: Vec<String> = Vec::new();
            let mut inherited = 0usize;
            let mut cache_hits = 0usize;
            for source in &sources {
                if resolved.contains_key(source) {
                    inherited += 1;
                    continue;
                }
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
                let batches = make_batches(
                    &pending,
                    settings.batch_size.max(1),
                    batch_char_budget(settings.batch_size),
                );
                for batch in batches {
                    if cancel.load(Ordering::Relaxed) {
                        cache.flush();
                        return Ok(None);
                    }
                    let texts: Vec<String> =
                        batch.iter().map(|&index| pending[index].clone()).collect();
                    let outcomes = translate(&texts, None);
                    let all_absent = outcomes.len() == texts.len()
                        && outcomes
                            .iter()
                            .all(|outcome| matches!(outcome, Err(Miss::Absent)));
                    if all_absent {
                        page_failed += texts.len();
                        failed_strings += texts.len();
                        for text in &texts {
                            result.misses.push(BookMissEntry {
                                mod_name: m.name.clone(),
                                page: page.target.clone(),
                                source: text.clone(),
                                reason: miss_label(Miss::Absent).to_string(),
                            });
                        }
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
                        let outcome = match outcome {
                            Ok(value) => Ok(value),
                            Err(first) => {
                                let retried = translate_one(&text, first, translate);
                                if retried.is_ok() {
                                    log_at(
                                        tx,
                                        LogLevel::Model,
                                        format!(
                                            "Книга {}: строка переведена повтором после «{}»",
                                            short(&page.target),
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
                                resolved.insert(text, value);
                                model_hits += 1;
                            }
                            Err(kind) => {
                                page_failed += 1;
                                failed_strings += 1;
                                result.misses.push(BookMissEntry {
                                    mod_name: m.name.clone(),
                                    page: page.target.clone(),
                                    source: text.clone(),
                                    reason: miss_label(kind).to_string(),
                                });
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
                    "Книга {}/{} · {}: {} строк (jar/пак {}{}{}{})",
                    processed_pages,
                    progress.total.max(processed_pages),
                    short(&page.target),
                    changed,
                    inherited,
                    if cache_hits > 0 {
                        format!(", кэш {cache_hits}")
                    } else {
                        String::new()
                    },
                    if model_hits > 0 {
                        format!(", модель {model_hits}")
                    } else {
                        String::new()
                    },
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

    fn empty_pack() -> PackBookPages {
        PackBookPages::new()
    }

    fn scan_empty_lang<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> BookCounts {
        let pack = empty_pack();
        let lang = BookLangMap::new();
        scan(
            archive,
            &ScanContext {
                pack_books: &pack,
                cache: None,
                lang: &lang,
            },
        )
    }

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
    fn heading_is_translated_and_template_placeholders_are_skipped() {
        let mut value = serde_json::json!({
            "heading": "Getting Started",
            "text": "#text",
            "title": "#heading",
            "name": "Book Name",
            "pages": [
                { "type": "patchouli:header", "text": "#heading" },
                { "type": "patchouli:text", "text": "#footer", "title": "#flavor" }
            ]
        });
        assert_eq!(
            collect_page_sources(&value),
            vec!["Getting Started".to_string(), "Book Name".to_string()]
        );
        let (sources, keys) = collect_page(&value);
        assert_eq!(sources, vec!["Getting Started", "Book Name"]);
        assert!(keys.is_empty());
        let translations = BTreeMap::from([
            ("Getting Started".to_string(), "С чего начать".to_string()),
            ("Book Name".to_string(), "Название книги".to_string()),
        ]);
        assert_eq!(apply_translations(&mut value, &translations), 2);
        assert_eq!(value["heading"], "С чего начать");
        assert_eq!(value["text"], "#text");
        assert_eq!(value["title"], "#heading");
        assert_eq!(value["pages"][1]["text"], "#footer");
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
        let (sources, keys) = collect_page(&value);
        assert_eq!(sources, vec!["Welcome to the book"]);
        assert_eq!(
            keys,
            vec![
                "apotheosis:adventure".to_string(),
                "book.apotheosis.name".to_string(),
                "patchouli:text".to_string()
            ]
        );
    }

    #[test]
    fn cyrillic_inside_macro_token_does_not_skip_english_prose() {
        assert!(book_needs_translation("Use $(кванты) wisely"));
        assert!(!book_needs_translation("$(кванты)"));
        assert!(!book_needs_translation("Уже русская строка"));
        assert!(!book_needs_translation("apotheosis:adventure"));
        assert!(!book_needs_translation("#text"));
        assert!(!book_needs_translation("#Level"));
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
    fn page_paths_are_validated_and_templates_are_skipped() {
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
        assert!(
            parse_page_path("assets/demo/patchouli_books/demo/en_us/templates/brew.json").is_none()
        );
        assert!(
            parse_page_path("assets/demo/patchouli_books/demo/en_us/Templates/brew.json").is_none()
        );
    }

    #[test]
    fn extract_page_translations_rejects_broken_values() {
        let en = serde_json::json!({
            "name": "Ruby",
            "description": "A shiny gem.",
            "title": "About rubies",
            "text": "First line.\nSecond line.",
            "heading": "Getting Started"
        });
        let ru = serde_json::json!({
            "name": "Рубин",
            "description": "A shiny gem.",
            "title": "О рубинах\n\n\n",
            "text": "Первая строка.\nВторая строка.",
            "heading": "С чего начать"
        });
        let map = extract_page_translations(&en, &ru);
        assert_eq!(map.get("Ruby").map(String::as_str), Some("Рубин"));
        assert!(!map.contains_key("A shiny gem."));
        assert!(!map.contains_key("About rubies"));
        assert_eq!(
            map.get("First line.\nSecond line.").map(String::as_str),
            Some("Первая строка.\nВторая строка.")
        );
        assert_eq!(
            map.get("Getting Started").map(String::as_str),
            Some("С чего начать")
        );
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
                    "assets/demo/patchouli_books/demo/en_us/templates/brew.json",
                    r##"{"processor": "Brew", "components": [{"type": "patchouli:text", "text": "#text"}], "name": "Template prose"}"##,
                ),
                (
                    "assets/demo/patchouli_books/demo/en_us/categories/keep.json",
                    r#"{"name": "Keep English", "text": "Human made"}"#,
                ),
                (
                    "assets/demo/patchouli_books/demo/ru_ru/categories/keep.json",
                    r#"{"name": "Ручной перевод", "text": "Сделанный человеком"}"#,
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

    fn default_settings() -> Settings {
        Settings::default()
    }

    #[test]
    fn fake_jar_is_scanned_and_packed() {
        let dir = temp_dir("pipeline");
        let jar = demo_jar(&dir);
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan_empty_lang(&mut archive);
        // keep.json полностью переведён в jar (ru_ru) и считается готовой
        // страницей; off — use_resource_pack: false, templates/ — не страницы
        // книги. Шаблоны и отключённая книга не считаются.
        assert_eq!(counts.books, 1);
        assert_eq!(counts.books_done, 0);
        assert_eq!(counts.pages, 3);
        assert_eq!(counts.pages_done, 1);
        assert_eq!(counts.pages_todo, 2);
        assert_eq!(counts.pages_write, 2);
        assert_eq!(counts.strings, 7);
        assert_eq!(counts.strings_todo, 5);
        drop(archive);

        let mut entry = ModEntry::new(jar.clone());
        entry.name = "Demo".to_string();
        entry.mod_id = "demo".to_string();
        apply_counts(&mut entry, &counts);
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
        let mut translate = |texts: &[String], _hint: Option<&str>| -> Vec<Result<String, Miss>> {
            texts
                .iter()
                .map(|text| {
                    map.get(text.as_str())
                        .map(|value| value.to_string())
                        .ok_or(Miss::Untranslated)
                })
                .collect()
        };

        let settings = default_settings();
        let mut cache = Cache::for_tests("pipeline");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let pack_books = empty_pack();
        let result = translate_with(
            &[entry],
            &pack_books,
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
        assert!(result.misses.is_empty());
        let names: Vec<&str> = result.files.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"assets/demo/patchouli_books/demo/ru_ru/categories/x.json"));
        assert!(names.contains(&"assets/demo/patchouli_books/demo/ru_ru/entries/page.json"));
        assert!(!names.iter().any(|name| name.contains("keep")
            || name.contains("off")
            || name.contains("templates")));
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
        let mut cache = Cache::for_tests("cache");
        cache.put("Ruby", "Рубин");
        let pack_books = empty_pack();
        let lang = BookLangMap::new();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: Some(&cache),
                lang: &lang,
            },
        );
        drop(archive);
        assert_eq!(counts.books, 1);
        assert_eq!(counts.books_done, 1);
        assert_eq!(counts.pages, 1);
        assert_eq!(counts.pages_done, 1);
        assert_eq!(counts.pages_todo, 0);
        assert_eq!(counts.pages_write, 1);
        assert_eq!(counts.strings, 1);
        assert_eq!(counts.strings_todo, 0);

        let mut entry = ModEntry::new(jar);
        entry.name = "Cache".to_string();
        apply_counts(&mut entry, &counts);

        let mut calls = 0usize;
        let mut translate = |texts: &[String], _hint: Option<&str>| -> Vec<Result<String, Miss>> {
            calls += texts.len();
            vec![Err(Miss::Absent); texts.len()]
        };
        let settings = default_settings();
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry],
            &pack_books,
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

    #[test]
    fn pack_pages_are_counted_and_merged_with_model() {
        let dir = temp_dir("pack-merge");
        let jar = dir.join("merge.jar");
        write_jar(
            &jar,
            &[(
                "assets/demo/patchouli_books/demo/en_us/entries/page.json",
                r#"{"name": "Ruby", "description": "A shiny gem."}"#,
            )],
        );
        let target = "assets/demo/patchouli_books/demo/ru_ru/entries/page.json";
        let mut pack_books = empty_pack();
        // В паке уже есть ручная правка одного поля — её не переводим заново.
        pack_books.insert(target.to_string(), serde_json::json!({"name": "Рубин"}));

        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let lang = BookLangMap::new();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: None,
                lang: &lang,
            },
        );
        drop(archive);
        assert_eq!(counts.books, 1);
        assert_eq!(counts.books_done, 0);
        assert_eq!(counts.pages, 1);
        assert_eq!(counts.pages_done, 0);
        assert_eq!(counts.pages_todo, 1);
        assert_eq!(counts.pages_write, 1);
        assert_eq!(counts.strings, 2);
        assert_eq!(counts.strings_todo, 1);

        let mut entry = ModEntry::new(jar);
        entry.name = "Pack".to_string();
        apply_counts(&mut entry, &counts);

        let mut requested: Vec<String> = Vec::new();
        let mut translate = |texts: &[String], _hint: Option<&str>| -> Vec<Result<String, Miss>> {
            requested.extend(texts.iter().cloned());
            texts
                .iter()
                .map(|text| {
                    if text == "A shiny gem." {
                        Ok("Блестящий самоцвет.".to_string())
                    } else {
                        Err(Miss::Untranslated)
                    }
                })
                .collect()
        };
        let settings = default_settings();
        let mut cache = Cache::for_tests("pack-merge");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry.clone()],
            &pack_books,
            &settings,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(requested, vec!["A shiny gem.".to_string()]);
        assert_eq!(result.pages, 1);
        assert_eq!(result.strings, 2);
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].0, target);
        let written: Value = serde_json::from_slice(&result.files[0].1).unwrap();
        assert_eq!(written["name"], "Рубин");
        assert_eq!(written["description"], "Блестящий самоцвет.");

        // После записи полной страницы в пак книга считается переведённой.
        let mut updated_pack = pack_books.clone();
        updated_pack.insert(target.to_string(), written);
        let mut archive =
            zip::ZipArchive::new(std::fs::File::open(&entry.source_path).unwrap()).unwrap();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &updated_pack,
                cache: None,
                lang: &lang,
            },
        );
        assert_eq!(counts.books_done, 1);
        assert_eq!(counts.pages_done, 1);
        assert_eq!(counts.pages_todo, 0);
        assert_eq!(counts.pages_write, 0);
        assert_eq!(counts.strings_todo, 0);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "mcmod-books-test-{}-pack-merge.json",
            std::process::id()
        )));
    }

    #[test]
    fn partially_translated_jar_page_is_completed_in_pack() {
        let dir = temp_dir("jar-partial");
        let jar = dir.join("partial.jar");
        write_jar(
            &jar,
            &[
                (
                    "assets/demo/patchouli_books/demo/en_us/entries/page.json",
                    r#"{"name": "Ruby", "heading": "Getting Started"}"#,
                ),
                (
                    "assets/demo/patchouli_books/demo/ru_ru/entries/page.json",
                    r#"{"name": "Рубин"}"#,
                ),
            ],
        );
        let pack_books = empty_pack();
        let lang = BookLangMap::new();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: None,
                lang: &lang,
            },
        );
        drop(archive);
        assert_eq!(counts.books, 1);
        assert_eq!(counts.books_done, 0);
        assert_eq!(counts.pages, 1);
        assert_eq!(counts.pages_done, 0);
        assert_eq!(counts.pages_todo, 1);
        assert_eq!(counts.pages_write, 1);
        assert_eq!(counts.strings, 2);
        assert_eq!(counts.strings_todo, 1);

        let mut entry = ModEntry::new(jar);
        entry.name = "Partial".to_string();
        apply_counts(&mut entry, &counts);
        let mut requested: Vec<String> = Vec::new();
        let mut translate = |texts: &[String], _hint: Option<&str>| -> Vec<Result<String, Miss>> {
            requested.extend(texts.iter().cloned());
            vec![Ok("С чего начать".to_string())]
        };
        let settings = default_settings();
        let mut cache = Cache::for_tests("jar-partial");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry],
            &pack_books,
            &settings,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(requested, vec!["Getting Started".to_string()]);
        assert_eq!(result.pages, 1);
        assert_eq!(result.strings, 2);
        let written: Value = serde_json::from_slice(&result.files[0].1).unwrap();
        assert_eq!(written["name"], "Рубин");
        assert_eq!(written["heading"], "С чего начать");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "mcmod-books-test-{}-jar-partial.json",
            std::process::id()
        )));
    }

    #[test]
    fn i18n_book_done_uses_lang_key_coverage() {
        let dir = temp_dir("i18n");
        let jar = dir.join("i18n.jar");
        write_jar(
            &jar,
            &[(
                "assets/demo/patchouli_books/guide/en_us/entries/page.json",
                r#"{"text": "guide.page.one", "title": "guide.page.two", "heading": "guide.page.unknown"}"#,
            )],
        );
        let pack_books = empty_pack();
        let mut lang = BookLangMap::new();
        let info = lang.entry("demo".to_string()).or_default();
        info.entries
            .insert("guide.page.one".to_string(), "Hello".to_string());
        info.entries
            .insert("guide.page.two".to_string(), "World".to_string());
        info.covered.insert("guide.page.one".to_string());

        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: None,
                lang: &lang,
            },
        );
        assert_eq!(counts.books, 1);
        assert_eq!(counts.books_done, 0);
        assert_eq!(counts.pages, 0);
        assert_eq!(counts.strings, 0);

        lang.get_mut("demo")
            .unwrap()
            .covered
            .insert("guide.page.two".to_string());
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: None,
                lang: &lang,
            },
        );
        // guide.page.unknown нет в en_us — ключ не учитывается.
        assert_eq!(counts.books, 1);
        assert_eq!(counts.books_done, 1);
        assert_eq!(counts.pages_write, 0);
        drop(archive);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_strings_are_retried_individually_with_hint() {
        let dir = temp_dir("retry");
        let jar = dir.join("retry.jar");
        write_jar(
            &jar,
            &[(
                "assets/demo/patchouli_books/demo/en_us/entries/page.json",
                r#"{"text": "Hello world", "title": "Second string"}"#,
            )],
        );
        let pack_books = empty_pack();
        let lang = BookLangMap::new();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: None,
                lang: &lang,
            },
        );
        drop(archive);
        assert_eq!(counts.pages, 1);
        assert_eq!(counts.strings, 2);
        let mut entry = ModEntry::new(jar);
        entry.name = "Retry".to_string();
        apply_counts(&mut entry, &counts);

        let mut calls: Vec<(Vec<String>, Option<String>)> = Vec::new();
        let mut translate = |texts: &[String], hint: Option<&str>| -> Vec<Result<String, Miss>> {
            calls.push((texts.to_vec(), hint.map(str::to_string)));
            texts
                .iter()
                .map(|text| match (text.as_str(), hint) {
                    ("Hello world", None) => Err(Miss::Truncated),
                    ("Second string", _) => Ok("Вторая строка".to_string()),
                    ("Hello world", Some(_)) => Ok("Привет мир".to_string()),
                    _ => Err(Miss::Absent),
                })
                .collect()
        };
        let settings = default_settings();
        let mut cache = Cache::for_tests("retry");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry],
            &pack_books,
            &settings,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0.len(), 2);
        assert!(calls[0].1.is_none());
        assert_eq!(calls[1].0, vec!["Hello world".to_string()]);
        let hint = calls[1].1.as_deref().unwrap_or("");
        assert!(hint.contains("оборван"), "подсказка: {hint}");
        assert!(result.misses.is_empty());
        assert_eq!(result.pages, 1);
        assert_eq!(result.strings, 2);
        let written: Value = serde_json::from_slice(&result.files[0].1).unwrap();
        assert_eq!(written["text"], "Привет мир");
        assert_eq!(written["title"], "Вторая строка");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "mcmod-books-test-{}-retry.json",
            std::process::id()
        )));
    }

    #[test]
    fn unrecoverable_book_string_is_reported_in_misses() {
        let dir = temp_dir("misses");
        let jar = dir.join("misses.jar");
        write_jar(
            &jar,
            &[(
                "assets/demo/patchouli_books/demo/en_us/entries/page.json",
                r#"{"text": "Cut off sentence.", "title": "Good line"}"#,
            )],
        );
        let pack_books = empty_pack();
        let lang = BookLangMap::new();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&jar).unwrap()).unwrap();
        let counts = scan(
            &mut archive,
            &ScanContext {
                pack_books: &pack_books,
                cache: None,
                lang: &lang,
            },
        );
        drop(archive);
        let mut entry = ModEntry::new(jar);
        entry.name = "Misses".to_string();
        apply_counts(&mut entry, &counts);

        let mut cut_calls = 0usize;
        let mut translate = |texts: &[String], _hint: Option<&str>| -> Vec<Result<String, Miss>> {
            texts
                .iter()
                .map(|text| {
                    if text == "Cut off sentence." {
                        cut_calls += 1;
                        Err(Miss::Truncated)
                    } else {
                        Ok("Хорошая строка".to_string())
                    }
                })
                .collect()
        };
        let settings = default_settings();
        let mut cache = Cache::for_tests("misses");
        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let mut progress = Progress::default();
        let result = translate_with(
            &[entry],
            &pack_books,
            &settings,
            &mut translate,
            &mut cache,
            &tx,
            &cancel,
            &mut progress,
        )
        .unwrap()
        .unwrap();
        // Первая попытка в батче + 2 индивидуальных повтора.
        assert_eq!(cut_calls, 1 + BOOK_RETRY_ATTEMPTS);
        assert_eq!(result.misses.len(), 1);
        assert_eq!(result.misses[0].source, "Cut off sentence.");
        assert_eq!(result.misses[0].reason, miss_label(Miss::Truncated));
        assert_eq!(
            result.misses[0].page,
            "assets/demo/patchouli_books/demo/ru_ru/entries/page.json"
        );
        assert_eq!(result.pages, 1);
        assert_eq!(result.strings, 1);
        let written: Value = serde_json::from_slice(&result.files[0].1).unwrap();
        assert_eq!(written["title"], "Хорошая строка");
        assert_eq!(written["text"], "Cut off sentence.");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "mcmod-books-test-{}-misses.json",
            std::process::id()
        )));
    }
}
