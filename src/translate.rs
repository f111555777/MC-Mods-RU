//! Пайплайн перевода: сбор строк, батчи, кэш, сборка ресурспака.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::library::{self, Library, Origin};
use crate::model::{LogLevel, LogLine, ModEntry, Phase, Progress};
use crate::pack::{
    PackSpec, copy_resource_pack, pack_file_name, update_resource_pack, write_resource_pack,
    write_resource_pack_from,
};
use crate::providers::{Translator, parse_translations, translation_valid, validate_translation};
use crate::settings::{LibraryMode, Settings};
use crate::text::{
    has_token_artifacts, is_mostly_code, looks_truncated, needs_translation, protect, restore,
    restore_formatting, strip_tokens, tokens_balanced,
};

pub const PROMPT_VERSION: &str = "v2";

#[derive(Debug)]
pub enum Event {
    Log(LogLine),
    Progress(Progress),
    Done(Outcome),
    Failed(String),
    Cancelled,
    Models(Vec<String>),
    ScanDoneGeneration(crate::model::ScanReport, u64),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TranslationReportEntry {
    pub namespace: String,
    pub key: String,
    pub mod_name: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug)]
pub struct Outcome {
    pub pack_path: PathBuf,
    pub translated: usize,
    pub cached: usize,
    pub library_hits: usize,
    pub manual_back: usize,
    pub skipped: usize,
    pub total: usize,
    pub untranslated: usize,
    pub missing: usize,
    pub broken: usize,
    pub truncated: usize,
    pub empty: usize,
    pub book_pages: usize,
    pub book_strings: usize,
    /// Строк книг, которые не удалось перевести даже повтором.
    pub book_misses: usize,
    /// Ключей/полей квестов FTB Quests записано или обновлено.
    pub quest_keys: usize,
    /// Строк квестов записано.
    pub quest_strings: usize,
    /// Строк/полей квестов, которые не удалось перевести.
    pub quest_misses: usize,
    pub report_path: Option<PathBuf>,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheMetadata {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    prompt_version: Option<String>,
    #[serde(default)]
    salt: Option<String>,
}

/// Кэш переводов: «модель + версия промпта + исходная строка» -> перевод.
#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    metadata: CacheMetadata,
    entries: HashMap<String, String>,
}

pub struct Cache {
    path: PathBuf,
    entries: HashMap<String, String>,
    dirty: bool,
    model_salt: String,
}

impl Cache {
    pub fn open(model: &str) -> Self {
        let path = crate::settings::data_dir().join("translations.json");
        let salt = cache_salt(model);
        let (entries, metadata_salt) = std::fs::read(&path)
            .ok()
            .filter(|bytes| bytes.len() <= 64 * 1024 * 1024)
            .and_then(|bytes| serde_json::from_slice::<CacheFile>(&bytes).ok())
            .map(|c| (c.entries, c.metadata.salt))
            .unwrap_or_else(|| {
                // Повреждённый или слишком большой кэш не считается пустым молча:
                // сохраняем резервный файл для восстановления вручную.
                if path.exists() {
                    let backup = path.with_extension("json.bad");
                    let _ = std::fs::copy(&path, backup);
                }
                (HashMap::new(), None)
            });
        // Если соль не совпадает с текущей моделью/промптом — старые ключи
        // недействительны, очищаем кэш.
        let entries = if metadata_salt.as_deref() == Some(salt.as_str()) {
            entries
        } else {
            HashMap::new()
        };
        Self {
            path,
            entries,
            dirty: false,
            model_salt: salt,
        }
    }

    fn key(&self, text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.model_salt.as_bytes());
        hasher.update([0u8]);
        hasher.update(text.as_bytes());
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Кэш для тестов: пишет во временную папку, не трогая рабочие данные.
    #[cfg(test)]
    pub(crate) fn for_tests(tag: &str) -> Self {
        Self {
            path: std::env::temp_dir().join(format!(
                "mcmod-books-test-{}-{tag}.json",
                std::process::id()
            )),
            entries: HashMap::new(),
            dirty: false,
            model_salt: cache_salt("test-model"),
        }
    }

    pub fn get(&self, text: &str) -> Option<&String> {
        self.entries.get(&self.key(text))
    }

    /// Старые версии кэша могли сохранить отказ модели или перевод без части
    /// плейсхолдеров — такие записи не отдаём, строку переведём заново.
    pub fn get_valid(&self, text: &str) -> Option<&String> {
        self.get(text)
            .filter(|value| translation_valid(text, value))
    }

    pub fn put(&mut self, text: &str, translation: &str) {
        let key = self.key(text);
        if self.entries.get(&key).map(|v| v.as_str()) != Some(translation) {
            self.entries.insert(key, translation.to_string());
            self.dirty = true;
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Удаляет мёртвые ключи — записи, исходники которых отсутствуют в `valid_sources`.
    pub fn prune_dead_keys(&mut self, valid_sources: &[String]) {
        let valid: std::collections::HashSet<String> =
            valid_sources.iter().map(|s| self.key(s)).collect();
        let before = self.entries.len();
        self.entries.retain(|k, _| valid.contains(k));
        if self.entries.len() != before {
            self.dirty = true;
        }
    }
    pub fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        if let Some(dir) = self.path.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
        }
        let file = CacheFile {
            metadata: CacheMetadata {
                model: None,
                prompt_version: Some(PROMPT_VERSION.to_string()),
                salt: Some(self.model_salt.clone()),
            },
            entries: self.entries.clone(),
        };
        let Ok(text) = serde_json::to_string(&file) else {
            return;
        };
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_err() {
            return;
        }
        if self.path.exists() {
            let backup = self.path.with_extension("json.bak");
            let _ = std::fs::copy(&self.path, backup);
        }
        if std::fs::rename(&tmp, &self.path).is_ok() {
            self.dirty = false;
        }
    }
}

/// Соль кэша. Хвостовой `|` оставлен для совместимости с ключами,
/// посчитанными до удаления глоссария (тогда он был пустым).
fn cache_salt(model: &str) -> String {
    format!("{model}|{PROMPT_VERSION}|")
}

struct NamespaceData {
    entries: BTreeMap<String, String>,
    existing: BTreeMap<String, String>,
}

pub fn run_job(
    mut settings: Settings,
    mods: Vec<ModEntry>,
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
) {
    // Паника в рабочем потоке не должна оставлять кнопку «Отмена» в вечном ожидании.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_job_inner(&mut settings, &mods, &tx, &cancel)
    }))
    .unwrap_or_else(|_| {
        Err(anyhow::anyhow!(
            "внутренняя ошибка (паника) — смотрите консоль, кэш сохранён"
        ))
    });
    match result {
        Ok(Some(outcome)) => {
            let _ = tx.send(Event::Done(outcome));
        }
        Ok(None) => {
            let _ = tx.send(Event::Cancelled);
        }
        Err(err) => {
            let _ = tx.send(Event::Failed(format!("{err:#}")));
        }
    }
}

fn log(tx: &Sender<Event>, message: impl Into<String>) {
    log_at(tx, LogLevel::Info, message);
}

fn log_at(tx: &Sender<Event>, level: LogLevel, message: impl Into<String>) {
    let _ = tx.send(Event::Log(LogLine::new(level, message)));
}

/// Переключает этап и сразу шлёт прогресс в UI (строка статуса обновляется мгновенно).
fn begin_phase(tx: &Sender<Event>, progress: &mut Progress, phase: Phase) {
    progress.phase = phase;
    progress.phase_started = Some(std::time::Instant::now());
    progress.phase_deadline = None;
    let _ = tx.send(Event::Progress(progress.clone()));
}

pub(crate) enum HitKind {
    Library,
    Cache,
}

pub(crate) fn resolve_translation(
    library: Option<&mut Library>,
    cache: &Cache,
    source: &str,
    mod_id: Option<&str>,
    namespace: Option<&str>,
    key: Option<&str>,
    mode: LibraryMode,
) -> Option<(HitKind, String)> {
    if let Some(library) = library {
        if let Some(entry) = library.lookup_valid(source, mod_id, namespace, key, mode) {
            // Старые записи могли сохраниться без цветовых кодов — возвращаем их.
            return Some((
                HitKind::Library,
                restore_formatting(source, &entry.target_text),
            ));
        }
    }
    if let Some(value) = cache.get_valid(source) {
        return Some((HitKind::Cache, restore_formatting(source, value)));
    }
    None
}

fn resolve_with_fresh(
    fresh: &HashMap<String, String>,
    library: Option<&mut Library>,
    cache: &Cache,
    source: &str,
    mod_id: Option<&str>,
    namespace: Option<&str>,
    key: Option<&str>,
    mode: LibraryMode,
) -> Option<String> {
    if let Some(value) = fresh.get(source) {
        return Some(value.clone());
    }
    resolve_translation(library, cache, source, mod_id, namespace, key, mode)
        .map(|(_, value)| value)
}

fn flush_library(
    library: Option<&mut Library>,
    pending: &mut Vec<library::GlobalInput>,
    tx: &Sender<Event>,
) {
    if pending.is_empty() {
        return;
    }
    if let Some(library) = library {
        match library.put_global_batch(pending) {
            Ok((written, skipped, rejected)) => {
                if written > 0 || rejected > 0 {
                    log(
                        tx,
                        format!(
                            "Библиотека: записано {} · пропущено {} · отброшено {}",
                            written, skipped, rejected
                        ),
                    );
                }
            }
            Err(err) => log_at(
                tx,
                LogLevel::Error,
                format!("Не удалось записать библиотеку: {err:#}"),
            ),
        }
    }
    pending.clear();
}

fn run_job_inner(
    settings: &mut Settings,
    mods: &[ModEntry],
    tx: &Sender<Event>,
    cancel: &AtomicBool,
) -> anyhow::Result<Option<Outcome>> {
    let model = settings.model().to_string();
    if model.is_empty() {
        anyhow::bail!("в настройках не указана модель");
    }

    // Валидация путей перед началом перевода.
    if settings.existing_pack && settings.pack_path().is_none() {
        anyhow::bail!(
            "включён режим «Учитывать готовый ресурспак», но путь к ресурспаку не указан — выберите zip или снимите галочку"
        );
    }
    let out_dir = settings.out_dir.trim();
    if out_dir.is_empty() {
        anyhow::bail!("не указана папка вывода ресурспака");
    }
    let out_dir = PathBuf::from(out_dir);

    // Preflight: минуты перевода не должны заканчиваться ошибкой пути.
    if let Some(target) = settings.pack_path() {
        let file = std::fs::File::open(&target).with_context(|| {
            format!(
                "готовый ресурспак не открывается: {} — проверьте путь в настройках",
                target.display()
            )
        })?;
        zip::ZipArchive::new(file).with_context(|| {
            format!(
                "готовый ресурспак повреждён или это не zip: {}",
                target.display()
            )
        })?;
    }
    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("не удалось создать папку {}", out_dir.display()))?;

    // 1. Собираем namespace -> строки (source), объединяя моды с общим namespace.
    let has_book_work = settings.books
        && mods
            .iter()
            .any(|m| m.selected && m.error.is_none() && m.has_book_work());
    let quests_dir = settings.quests.then(|| {
        mods.iter()
            .find(|m| m.is_quests && m.selected && m.error.is_none() && m.has_quest_work())
            .map(|m| m.source_path.clone())
    });
    let quests_dir = quests_dir.flatten();
    let has_quest_work = quests_dir.is_some();
    let mut namespaces: BTreeMap<String, NamespaceData> = BTreeMap::new();
    for m in mods {
        if !m.selected || m.error.is_some() {
            continue;
        }
        for ns in &m.namespaces {
            let slot = namespaces
                .entry(ns.namespace.clone())
                .or_insert_with(|| NamespaceData {
                    entries: BTreeMap::new(),
                    existing: BTreeMap::new(),
                });
            for (k, v) in &ns.entries {
                slot.entries.insert(k.clone(), v.clone());
            }
            for (k, v) in &ns.existing {
                slot.existing.insert(k.clone(), v.clone());
            }
        }
    }
    if namespaces.is_empty() && !has_book_work && !has_quest_work {
        anyhow::bail!(
            "не выбрано ни одного мода с локализацией, книгами Patchouli или квестами FTB Quests"
        );
    }

    // 2. Что нужно перевести.
    let mut cache = Cache::open(&model);
    log_at(
        tx,
        LogLevel::Model,
        format!("Кэш переводов: {} строк · модель: {model}", cache.len()),
    );

    let library_path = library::resolve_path(settings);
    let mut library: Option<Library> = if settings.library_enabled {
        match Library::open(&library_path) {
            Ok(lib) => {
                if let Ok(stats) = lib.stats() {
                    log(
                        tx,
                        format!(
                            "Библиотека: {} строк ({} global / {} mod) · {}",
                            stats.total,
                            stats.global,
                            stats.mod_entries,
                            stats.path.display()
                        ),
                    );
                }
                Some(lib)
            }
            Err(err) => {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!("Библиотека недоступна, продолжаю без неё: {err:#}"),
                );
                None
            }
        }
    } else {
        None
    };

    if settings.library_migrate_legacy {
        if let Some(library) = library.as_mut() {
            let cache_path = crate::settings::data_dir().join("translations.json");
            let mut sources: Vec<String> = namespaces
                .values()
                .flat_map(|data| data.entries.keys().cloned())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            sources.sort();
            match library.migrate_legacy_cache(&cache_path, &sources, &model, PROMPT_VERSION) {
                Ok(report)
                    if report.imported > 0 || report.rejected > 0 || report.not_found > 0 =>
                {
                    log(
                        tx,
                        format!(
                            "Миграция старого кэша: импортировано {} · уже было {} · не найдено {} · отброшено {}",
                            report.imported,
                            report.skipped_existing,
                            report.not_found,
                            report.rejected
                        ),
                    );
                }
                Ok(_) => {}
                Err(err) => log_at(
                    tx,
                    LogLevel::Warn,
                    format!("Миграция старого кэша пропущена: {err:#}"),
                ),
            }
            // Миграция одноразовая: после попытки (успешной или нет) флаг снимаем,
            // иначе при исправленном пути она будет выполняться каждый прогон.
            settings.library_migrate_legacy = false;
            if let Err(err) = settings.save() {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!("Не удалось сохранить настройки после миграции кэша: {err:#}"),
                );
            }
        }
    }

    if settings.library_harvest {
        if let Some(library) = library.as_mut() {
            let mut harvested = 0usize;
            for mod_entry in mods.iter().filter(|m| m.selected && m.error.is_none()) {
                for ns in &mod_entry.namespaces {
                    if ns.mod_existing.is_empty() {
                        continue;
                    }
                    let pairs: Vec<(String, String, String)> = ns
                        .entries
                        .iter()
                        .filter_map(|(key, source)| {
                            ns.mod_existing
                                .get(key)
                                .map(|target| (key.clone(), source.clone(), target.clone()))
                        })
                        .collect();
                    match library.harvest_mod(
                        &mod_entry.mod_id,
                        &mod_entry.name,
                        &ns.namespace,
                        &pairs,
                        Origin::Mod,
                    ) {
                        Ok((written, skipped, rejected)) => {
                            harvested += written;
                            if rejected > 0 {
                                log_at(
                                    tx,
                                    LogLevel::Warn,
                                    format!(
                                        "Harvest {}: отброшено {} записей",
                                        mod_entry.mod_id, rejected
                                    ),
                                );
                            }
                            let _ = skipped;
                        }
                        Err(err) => log_at(
                            tx,
                            LogLevel::Warn,
                            format!("Harvest {} пропущен: {err:#}", mod_entry.mod_id),
                        ),
                    }
                }
            }
            if harvested > 0 {
                log(
                    tx,
                    format!("Засевали библиотеку из ru_ru: {harvested} строк"),
                );
            }

            // Pack-значения тоже засеваем, но только когда ключ однозначно
            // относится к одному моду: в combined-паке иначе непонятно, чья правка.
            if let Some(pack_path) = settings.pack_path() {
                if let Ok(pack) = crate::packsource::load(&pack_path) {
                    let mut key_sources: HashMap<(String, String), Vec<(String, String, String)>> =
                        HashMap::new();
                    for mod_entry in mods.iter().filter(|m| m.selected && m.error.is_none()) {
                        for ns in &mod_entry.namespaces {
                            for (key, source) in &ns.entries {
                                key_sources
                                    .entry((ns.namespace.clone(), key.clone()))
                                    .or_default()
                                    .push((
                                        mod_entry.mod_id.clone(),
                                        mod_entry.name.clone(),
                                        source.clone(),
                                    ));
                            }
                        }
                    }
                    let mut pack_harvested = 0usize;
                    let mut pack_rejected = 0usize;
                    let mut pack_inputs: Vec<library::ModInput> = Vec::new();
                    for (namespace, values) in &pack {
                        for (key, value) in values {
                            let Some(locations) =
                                key_sources.get(&(namespace.clone(), key.clone()))
                            else {
                                continue;
                            };
                            if locations.len() != 1 {
                                continue;
                            }
                            let (mod_id, mod_name, source) = &locations[0];
                            if value.trim().is_empty() || value == source {
                                continue;
                            }
                            pack_inputs.push(library::ModInput {
                                mod_id: mod_id.clone(),
                                mod_name: mod_name.clone(),
                                namespace: namespace.clone(),
                                key: key.clone(),
                                source: source.clone(),
                                target: value.clone(),
                                origin: Origin::Pack,
                                model: None,
                                prompt_version: None,
                                glossary_hash: None,
                            });
                        }
                    }
                    if !pack_inputs.is_empty() {
                        match library.put_mod_batch(&pack_inputs) {
                            Ok((written, _, rejected)) => {
                                pack_harvested = written;
                                pack_rejected = rejected;
                            }
                            Err(err) => log_at(
                                tx,
                                LogLevel::Warn,
                                format!("Harvest pack пропущен: {err:#}"),
                            ),
                        }
                    }
                    if pack_harvested > 0 {
                        log(
                            tx,
                            format!("Засевали библиотеку из пакета: {pack_harvested} строк"),
                        );
                    }
                    if pack_rejected > 0 {
                        log_at(
                            tx,
                            LogLevel::Warn,
                            format!("Harvest pack: отброшено {} записей", pack_rejected),
                        );
                    }
                }
            }
        }
    }

    let mut queue: Vec<String> = Vec::new();
    let mut source_locations: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    let mut namespace_mods: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut key_sources: HashMap<(String, String), Vec<(String, String, String)>> = HashMap::new();
    let mut skipped = 0usize;
    let mut already = 0usize;
    let mut existing_count = 0usize;
    let mut library_hits = 0usize;
    let mut cache_hits = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    for mod_entry in mods {
        if !mod_entry.selected || mod_entry.error.is_some() {
            continue;
        }
        for ns in &mod_entry.namespaces {
            namespace_mods
                .entry(ns.namespace.clone())
                .or_default()
                .insert(mod_entry.mod_id.clone());
            for (key, src) in &ns.entries {
                source_locations.entry(src.clone()).or_default().push((
                    ns.namespace.clone(),
                    key.clone(),
                    mod_entry.name.clone(),
                ));
                key_sources
                    .entry((ns.namespace.clone(), key.clone()))
                    .or_default()
                    .push((
                        mod_entry.mod_id.clone(),
                        mod_entry.name.clone(),
                        src.clone(),
                    ));
            }
        }
    }

    for (ns, data) in &namespaces {
        let mod_id = namespace_mods.get(ns).and_then(|mods| {
            if mods.len() == 1 {
                mods.iter().next().cloned()
            } else {
                None
            }
        });
        for (key, src) in &data.entries {
            if data.existing.contains_key(key) {
                existing_count += 1;
                already += 1;
                continue;
            }
            if !needs_translation(src, settings.skip_non_latin)
                || is_mostly_code(&strip_tokens(src))
            {
                skipped += 1;
                continue;
            }
            match resolve_translation(
                library.as_mut(),
                &cache,
                src,
                mod_id.as_deref(),
                Some(ns.as_str()),
                Some(key.as_str()),
                settings.library_mode,
            ) {
                Some((HitKind::Library, _)) => {
                    library_hits += 1;
                    already += 1;
                }
                Some((HitKind::Cache, _)) => {
                    cache_hits += 1;
                    already += 1;
                }
                None => {
                    if seen.insert(src.clone()) {
                        queue.push(src.clone());
                    }
                }
            }
        }
    }

    // Вычищаем мёртвые ключи кэша: исходники, которых больше нет в прогоне.
    // Строки книг живут в том же кэше, поэтому их тоже считаем живыми.
    let mut all_sources: Vec<String> = namespaces
        .values()
        .flat_map(|data| data.entries.keys().cloned())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    if has_book_work {
        all_sources.extend(crate::books::collect_sources(mods));
    }
    if let Some(dir) = &quests_dir {
        all_sources.extend(crate::quests::collect_sources(dir));
    }
    cache.prune_dead_keys(&all_sources);

    let mut total = queue.len();
    if let Some(limit) = settings.max_strings {
        if total > limit {
            queue.truncate(limit);
            total = queue.len();
            log_at(
                tx,
                LogLevel::Warn,
                format!("Ограничение отладки: перевожу только {total} строк"),
            );
        }
    }

    log(
        tx,
        format!(
            "Строк всего: {} · уже есть: {} (из мода/пака {}, библиотека {}, кэш {}) · к переводу: {} · пропущено: {}",
            namespaces.values().map(|d| d.entries.len()).sum::<usize>(),
            already,
            existing_count,
            library_hits,
            cache_hits,
            total,
            skipped
        ),
    );

    let mut translated_now = 0usize;
    let mut fresh: HashMap<String, String> = HashMap::new();
    let mut pending_library: Vec<library::GlobalInput> = Vec::new();
    let manual_back = 0usize;
    let mut untranslated = 0usize;
    let mut missing = 0usize;
    let mut broken = 0usize;
    let mut truncated = 0usize;
    let mut empty = 0usize;
    let mut report_entries: Vec<TranslationReportEntry> = Vec::new();
    let mut progress = Progress {
        total,
        done: 0,
        label: if total > 0 {
            String::from("подготовка")
        } else {
            String::from("сборка ресурспака")
        },
        started: Some(std::time::Instant::now()),
        progress_dir: settings.progress_dir.clone(),
        phase: if total > 0 {
            Phase::Prepare
        } else {
            Phase::Build
        },
        phase_started: Some(std::time::Instant::now()),
        model: model.clone(),
        max_attempts: 3,
        cache_hits,
        library_hits,
        skipped,
        ..Default::default()
    };
    let _ = tx.send(Event::Progress(progress.clone()));

    let translator = if total > 0 || has_book_work || has_quest_work {
        let translator = Translator::new(settings);
        log_at(
            tx,
            LogLevel::Model,
            format!("Провайдер: {}", translator.describe()),
        );
        Some(translator)
    } else {
        None
    };

    if total > 0 {
        let translator = translator
            .as_ref()
            .expect("переводчик создан, когда есть строки для перевода");
        let _ = progress.save();

        let batch_budget = batch_char_budget(settings.batch_size);
        let batches = make_batches(&queue, settings.batch_size.max(1), batch_budget);
        progress.batch_total = batches.len();
        log_at(
            tx,
            LogLevel::Info,
            format!(
                "Батчей: {} · строк в запросе: до {} · символов в запросе: до {}",
                batches.len(),
                settings.batch_size.max(1),
                batch_budget
            ),
        );
        let mut retry_requests = 0usize;
        let mut recovered = 0usize;
        let mut lost = 0usize;

        for (batch_index, batch) in batches.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                cache.flush();
                flush_library(library.as_mut(), &mut pending_library, tx);
                return Ok(None);
            }

            let batch_started = std::time::Instant::now();
            let lost_before = lost;
            let recovered_before = recovered;
            let texts: Vec<String> = batch.iter().map(|i| queue[*i].clone()).collect();
            let protected: Vec<(String, Vec<String>)> = texts.iter().map(|t| protect(t)).collect();
            let payload: Vec<String> = protected.iter().map(|p| p.0.clone()).collect();
            let prompt = build_prompt(&payload, false);
            let schema = response_schema(payload.len());

            progress.batch_index = batch_index + 1;
            progress.batch_size = batch.len();
            progress.label = short(&texts[0]);
            log_at(
                tx,
                LogLevel::Model,
                format!(
                    "Батч {}/{} → {}: {} строк · «{}»",
                    batch_index + 1,
                    batches.len(),
                    model,
                    batch.len(),
                    progress.label
                ),
            );

            let mut completed = None;
            for attempt in 0..=2 {
                if cancel.load(Ordering::Relaxed) {
                    cache.flush();
                    flush_library(library.as_mut(), &mut pending_library, tx);
                    return Ok(None);
                }
                progress.attempt = attempt as u32 + 1;
                begin_phase(tx, &mut progress, Phase::Request);
                match translator.complete(&prompt, Some(&schema)) {
                    Ok(raw) => {
                        completed = Some(raw);
                        break;
                    }
                    Err(err) => {
                        cache.flush();
                        flush_library(library.as_mut(), &mut pending_library, tx);
                        log_at(
                            tx,
                            LogLevel::Error,
                            format!(
                                "Ошибка запроса (батч {}/{}, попытка {}/{}): {err:#}",
                                batch_index + 1,
                                batches.len(),
                                attempt + 1,
                                progress.max_attempts
                            ),
                        );
                        let api = err.downcast_ref::<crate::providers::ApiError>();
                        // 401/404 и прочие 4xx повтором не лечатся, 429 — лечится.
                        let fatal =
                            api.is_some_and(|e| (400..500).contains(&e.status) && e.status != 429);
                        if fatal || attempt == 2 {
                            break;
                        }
                        let delay = api.and_then(|e| e.retry_after).unwrap_or(2u64 << attempt);
                        let wait = delay.min(60);
                        log_at(tx, LogLevel::Warn, format!("Повтор через {delay} с"));
                        progress.phase = Phase::RetryWait;
                        progress.phase_started = Some(std::time::Instant::now());
                        progress.phase_deadline =
                            Some(std::time::Instant::now() + std::time::Duration::from_secs(wait));
                        let _ = tx.send(Event::Progress(progress.clone()));
                        std::thread::sleep(std::time::Duration::from_secs(wait));
                    }
                }
            }

            match completed {
                Some(raw) => {
                    begin_phase(tx, &mut progress, Phase::Verify);
                    let parsed = parse_translations(&raw, &payload);
                    let mut resolved: Vec<Option<String>> = Vec::with_capacity(batch.len());
                    let mut reasons: Vec<Miss> = Vec::with_capacity(batch.len());
                    for (position, slot) in parsed.into_iter().enumerate() {
                        match judge(slot, &queue[batch[position]], &protected[position].1, false) {
                            Ok(value) => {
                                resolved.push(Some(value));
                                reasons.push(Miss::Absent);
                            }
                            Err(kind) => {
                                resolved.push(None);
                                reasons.push(kind);
                            }
                        }
                    }

                    if resolved.iter().any(Option::is_none) {
                        let count =
                            |kind: Miss| reasons.iter().filter(|reason| **reason == kind).count();
                        log_at(
                            tx,
                            LogLevel::Warn,
                            format!(
                                "Частичный ответ: {}/{} строк (нет в ответе: {}, битые маркеры: {}, пусто: {}, обрыв: {}, осталось английским: {}) — дозапрашиваю",
                                resolved.iter().filter(|slot| slot.is_some()).count(),
                                batch.len(),
                                count(Miss::Absent),
                                count(Miss::Broken),
                                count(Miss::Empty),
                                count(Miss::Truncated),
                                count(Miss::Untranslated),
                            ),
                        );

                        // Разделяем «осталось английским» от прочих промахов:
                        // для них — один повтор с отдельной подсказкой, и если
                        // снова латиница — записываем Origin::Retain (бренд/имя),
                        // чтобы не гонять каждый запуск и не засорять отчёт.
                        let untranslated_positions: Vec<usize> = (0..batch.len())
                            .filter(|&p| resolved[p].is_none() && reasons[p] == Miss::Untranslated)
                            .collect();
                        let other_missed: Vec<usize> = (0..batch.len())
                            .filter(|&p| resolved[p].is_none() && reasons[p] != Miss::Untranslated)
                            .collect();

                        if !untranslated_positions.is_empty() {
                            let retry_sources: Vec<String> = untranslated_positions
                                .iter()
                                .map(|&p| queue[batch[p]].clone())
                                .collect();
                            retry_requests += 1;
                            begin_phase(tx, &mut progress, Phase::Recover);
                            let second = request_many(
                                translator,
                                &retry_sources,
                                Some("переведи, это не бренд"),
                                false,
                                tx,
                            );
                            for (idx, &position) in untranslated_positions.iter().enumerate() {
                                match &second[idx] {
                                    Ok(value) => {
                                        resolved[position] = Some(value.clone());
                                        recovered += 1;
                                    }
                                    Err(Miss::Untranslated) => {
                                        // Ainda латиница после подсказки — фиксируем как Retain.
                                        let source = &queue[batch[position]];
                                        cache.put(source, source);
                                        if let Some(lib) = library.as_mut() {
                                            let _ = lib.put_global_batch(&[library::GlobalInput {
                                                source: source.clone(),
                                                target: source.clone(),
                                                origin: Origin::Retain,
                                                model: Some(model.clone()),
                                                prompt_version: Some(PROMPT_VERSION.to_string()),
                                                glossary_hash: None,
                                            }]);
                                        }
                                        resolved[position] = Some(source.clone());
                                        recovered += 1;
                                    }
                                    Err(kind) => reasons[position] = *kind,
                                }
                            }
                        }

                        // Один запрос на все остальные недостающие строки вместо N отдельных.
                        if !other_missed.is_empty() {
                            let retry_sources: Vec<String> = other_missed
                                .iter()
                                .map(|&p| queue[batch[p]].clone())
                                .collect();
                            retry_requests += 1;
                            begin_phase(tx, &mut progress, Phase::Recover);
                            let second = request_many(translator, &retry_sources, None, false, tx);
                            for (idx, &position) in other_missed.iter().enumerate() {
                                match &second[idx] {
                                    Ok(value) => {
                                        resolved[position] = Some(value.clone());
                                        recovered += 1;
                                    }
                                    Err(kind) => reasons[position] = *kind,
                                }
                            }
                        }

                        // По одной добиваем только то, что модель реально потеряла.
                        // Строки, которые она намеренно оставила английскими
                        // (бренды, ники), повторно не гоняем.
                        let left: Vec<usize> = resolved
                            .iter()
                            .enumerate()
                            .filter(|(position, slot)| {
                                slot.is_none() && reasons[*position] != Miss::Untranslated
                            })
                            .map(|(position, _)| position)
                            .collect();
                        if !left.is_empty() {
                            log_at(
                                tx,
                                LogLevel::Warn,
                                format!(
                                    "Дозапрос не помог для {} строк — пробую по одной",
                                    left.len()
                                ),
                            );
                            for position in left {
                                if cancel.load(Ordering::Relaxed) {
                                    cache.flush();
                                    flush_library(library.as_mut(), &mut pending_library, tx);
                                    return Ok(None);
                                }
                                let source = queue[batch[position]].clone();
                                retry_requests += 1;
                                let one = request_many(
                                    translator,
                                    std::slice::from_ref(&source),
                                    None,
                                    false,
                                    tx,
                                );
                                if let Some(Ok(value)) = one.into_iter().next() {
                                    resolved[position] = Some(value);
                                    recovered += 1;
                                }
                            }
                        }
                    }

                    begin_phase(tx, &mut progress, Phase::Save);
                    for (position, slot) in resolved.into_iter().enumerate() {
                        let source = &queue[batch[position]];
                        match slot {
                            Some(value) => {
                                cache.put(source, &value);
                                fresh.insert(source.clone(), value.clone());
                                pending_library.push(library::GlobalInput {
                                    source: source.clone(),
                                    target: value,
                                    origin: Origin::Model,
                                    model: Some(model.clone()),
                                    prompt_version: Some(PROMPT_VERSION.to_string()),
                                    glossary_hash: None,
                                });
                                if pending_library.len() >= 256 {
                                    flush_library(library.as_mut(), &mut pending_library, tx);
                                }
                                translated_now += 1;
                            }
                            None => {
                                lost += 1;
                                let reason = reasons[position];
                                match reason {
                                    Miss::Untranslated => untranslated += 1,
                                    Miss::Absent => missing += 1,
                                    Miss::Broken => broken += 1,
                                    Miss::Truncated => truncated += 1,
                                    Miss::Empty => empty += 1,
                                    Miss::LineBreaks => broken += 1,
                                }
                                if let Some(locations) = source_locations.get(source) {
                                    for (namespace, key, mod_name) in locations {
                                        report_entries.push(TranslationReportEntry {
                                            namespace: namespace.clone(),
                                            key: key.clone(),
                                            mod_name: mod_name.clone(),
                                            source: source.clone(),
                                            reason: miss_label(reason).to_string(),
                                        });
                                    }
                                }
                                log_at(
                                    tx,
                                    LogLevel::Warn,
                                    format!(
                                        "Строка осталась без перевода ({}): {}",
                                        miss_label(reason),
                                        short(source)
                                    ),
                                );
                            }
                        }
                        progress.done += 1;
                    }
                }
                None => {
                    // Батч не удался: строки уходят в отчёт, остальные моды переводим дальше.
                    begin_phase(tx, &mut progress, Phase::Save);
                    log_at(
                        tx,
                        LogLevel::Error,
                        format!(
                            "Батч из {} строк пропущен из-за ошибок запроса",
                            batch.len()
                        ),
                    );
                    for index in batch {
                        lost += 1;
                        missing += 1;
                        progress.done += 1;
                        let source = &queue[*index];
                        if let Some(locations) = source_locations.get(source) {
                            for (namespace, key, mod_name) in locations {
                                report_entries.push(TranslationReportEntry {
                                    namespace: namespace.clone(),
                                    key: key.clone(),
                                    mod_name: mod_name.clone(),
                                    source: source.clone(),
                                    reason: "ошибка запроса".to_string(),
                                });
                            }
                        }
                    }
                }
            }

            let batch_secs = batch_started.elapsed().as_secs_f64();
            let lost_batch = lost - lost_before;
            let recovered_batch = recovered - recovered_before;
            progress.translated_now = translated_now;
            progress.retries = retry_requests;
            progress.recovered = recovered;
            progress.lost = lost;
            progress.label = batch
                .first()
                .and_then(|i| queue.get(*i))
                .map(|t| short(t))
                .unwrap_or_default();
            let batch_note = if recovered_batch > 0 {
                format!(" · дозапрос +{recovered_batch}")
            } else {
                String::new()
            };
            if lost_batch == 0 {
                log_at(
                    tx,
                    LogLevel::Ok,
                    format!(
                        "Батч {}/{} · {}/{} строк · {:.1} с{batch_note}",
                        batch_index + 1,
                        batches.len(),
                        batch.len(),
                        batch.len(),
                        batch_secs
                    ),
                );
            } else {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!(
                        "Батч {}/{} · переведено {}/{} строк · без перевода {lost_batch} · {:.1} с{batch_note}",
                        batch_index + 1,
                        batches.len(),
                        batch.len() - lost_batch,
                        batch.len(),
                        batch_secs
                    ),
                );
            }
            let _ = tx.send(Event::Progress(progress.clone()));
            let _ = progress.save();
            if batch_index % 5 == 4 {
                cache.flush();
                flush_library(library.as_mut(), &mut pending_library, tx);
            }
        }

        if retry_requests > 0 {
            log(
                tx,
                format!(
                    "Дозапросы: {retry_requests} · добрано строк: {recovered} · осталось без перевода: {lost}"
                ),
            );
        }
        cache.flush();
        flush_library(library.as_mut(), &mut pending_library, tx);
    }

    // 2b. Книги Patchouli: переводим выбранные страницы общим кэшем и копим
    // файлы для добавления в тот же ресурспак.
    let mut book_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut book_pages = 0usize;
    let mut book_strings = 0usize;
    let mut book_misses: Vec<crate::books::BookMissEntry> = Vec::new();
    if has_book_work {
        cache.flush();
        flush_library(library.as_mut(), &mut pending_library, tx);
        let translator = translator
            .as_ref()
            .expect("переводчик создан, когда есть книги для перевода");
        // Готовые ru_ru-страницы выбранного ресурспака: их не переводим заново,
        // неполные — дополняем и перезаписываем.
        let pack_books = match settings.pack_path() {
            Some(path) => match crate::packsource::load_book_pages(&path) {
                Ok(pages) => pages,
                Err(err) => {
                    log_at(
                        tx,
                        LogLevel::Warn,
                        format!("Страницы книг из ресурспака не прочитаны: {err:#}"),
                    );
                    Default::default()
                }
            },
            None => Default::default(),
        };
        match crate::books::translate_selected(
            mods,
            &pack_books,
            settings,
            translator,
            &mut cache,
            tx,
            cancel,
            &mut progress,
        ) {
            Ok(Some(result)) => {
                book_pages = result.pages;
                book_strings = result.strings;
                book_files = result.files;
                book_misses = result.misses;
                let miss_note = if book_misses.is_empty() {
                    String::new()
                } else {
                    format!(" · без перевода {}", book_misses.len())
                };
                if book_pages > 0 {
                    log_at(
                        tx,
                        LogLevel::Ok,
                        format!(
                            "Книги Patchouli: готово страниц {} · строк {}{}",
                            book_pages, book_strings, miss_note
                        ),
                    );
                } else {
                    log_at(
                        tx,
                        LogLevel::Warn,
                        format!(
                            "Книги Patchouli: не удалось перевести ни одной страницы{miss_note}"
                        ),
                    );
                }
            }
            Ok(None) => {
                cache.flush();
                flush_library(library.as_mut(), &mut pending_library, tx);
                return Ok(None);
            }
            Err(err) => {
                cache.flush();
                log_at(
                    tx,
                    LogLevel::Error,
                    format!("Ошибки при переводе книг Patchouli: {err:#}"),
                );
            }
        }
        let _ = progress.save();
    }

    // 2c. Квесты FTB Quests: modern — пишем lang/ru_ru.snbt (и чиним испорченные
    // split-файлы), legacy — правим главы на месте с резервными копиями.
    let mut quest_result: Option<crate::quests::QuestTranslation> = None;
    if let Some(quests_dir) = &quests_dir {
        cache.flush();
        flush_library(library.as_mut(), &mut pending_library, tx);
        let translator = translator
            .as_ref()
            .expect("переводчик создан, когда есть квесты для перевода");
        match crate::quests::translate_dir(
            quests_dir,
            settings,
            translator,
            &mut cache,
            tx,
            cancel,
            &mut progress,
        ) {
            Ok(Some(result)) => quest_result = Some(result),
            Ok(None) => {
                cache.flush();
                flush_library(library.as_mut(), &mut pending_library, tx);
                return Ok(None);
            }
            Err(err) => {
                cache.flush();
                log_at(
                    tx,
                    LogLevel::Error,
                    format!("Ошибки при переводе квестов FTB Quests: {err:#}"),
                );
            }
        }
        let _ = progress.save();
    }
    // Квесты считаются сделанными, только если есть что показать: записанные
    // ключи или отчёт о пропусках (иначе при полностью готовых квестах не
    // создаём пустой каркас ресурспака).
    let quest_done = quest_result.as_ref().is_some_and(|q| {
        q.mode != crate::quests::QuestMode::None && (q.keys > 0 || !q.misses.is_empty())
    });
    let quest_keys = quest_result.as_ref().map(|q| q.keys).unwrap_or(0);
    let quest_strings = quest_result.as_ref().map(|q| q.strings).unwrap_or(0);
    let quest_misses: Vec<crate::quests::QuestMissEntry> =
        quest_result.map(|q| q.misses).unwrap_or_default();

    progress.phase = Phase::Build;
    progress.phase_started = Some(std::time::Instant::now());
    progress.phase_deadline = None;
    progress.label = String::from("сборка ресурспака");
    let _ = tx.send(Event::Progress(progress.clone()));

    // 3. Собираем итоговые локализации.
    let pack_name = if settings.auto_pack_name || settings.pack_name.trim().is_empty() {
        crate::model::suggested_pack_name(mods)
    } else {
        settings.pack_name.trim().to_string()
    };
    let existing_source = settings.pack_path();
    // Готовый пак дописывается на месте, только если имя пака не меняли.
    // Если пользователь указал другое имя — собираем новый zip в папке вывода
    // на основе выбранного, не трогая исходник.
    let continue_existing = existing_source
        .as_ref()
        .is_some_and(|source| pack_name_matches_path(source, &pack_name));
    let output_path = if continue_existing {
        existing_source
            .clone()
            .expect("continue_existing возможен только при выбранном готовом паке")
    } else {
        out_dir.join(format!("{}.zip", pack_file_name(&pack_name)))
    };
    // Правки, сделанные руками в прошлом паке, должны пережить пересборку:
    // значение, отличающееся от свежего перевода, считаем ручной правкой.
    let previous = crate::packsource::load(&output_path).unwrap_or_default();
    // В пак попадает только перевод: английский исходник перекрыл бы ru_ru.json мода.
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (ns, data) in &namespaces {
        let mod_id = namespace_mods.get(ns).and_then(|mods| {
            if mods.len() == 1 {
                mods.iter().next().cloned()
            } else {
                None
            }
        });
        let mut slot: BTreeMap<String, String> = BTreeMap::new();
        for (key, src) in &data.entries {
            let generated = if let Some(existing) = data.existing.get(key) {
                Some(existing.clone())
            } else {
                resolve_with_fresh(
                    &fresh,
                    library.as_mut(),
                    &cache,
                    src,
                    mod_id.as_deref(),
                    Some(ns.as_str()),
                    Some(key.as_str()),
                    settings.library_mode,
                )
            };
            let manual = previous.get(ns).and_then(|m| m.get(key));
            let (value, _manual_override) = match generated {
                Some(value) => match manual {
                    Some(manual) if *manual != value => (manual.clone(), Some(manual.clone())),
                    _ => (value, None),
                },
                None => match manual {
                    Some(manual) => (manual.clone(), Some(manual.clone())),
                    None => continue,
                },
            };
            // Значения из предыдущего пака используются в выходном ресурспаке
            // (сохраняют ручную правку пользователя), но не записываются в
            // библиотеку как Origin::Manual: старое машинное вычисление из
            // прошлого пака не является явной правкой пользователя.
            slot.insert(key.clone(), value);
        }
        if !slot.is_empty() {
            out.insert(ns.clone(), slot);
        }
    }

    let has_lang_out = !out.is_empty();
    let lang_count: usize = out.values().map(|m| m.len()).sum();
    if !has_lang_out && book_files.is_empty() && !quest_done {
        anyhow::bail!("нечего записывать: нет ни одного перевода");
    }
    let in_place = existing_source.is_some() && continue_existing;
    let pack_path = if let Some(source) = existing_source {
        if continue_existing {
            if has_lang_out {
                let path = update_resource_pack(
                    &source,
                    &out,
                    crate::pack::format_for(settings.pack_format),
                )?;
                log_at(
                    tx,
                    LogLevel::Ok,
                    format!(
                        "Дописан в готовый ресурспак: {} · namespace: {} · строк: {}",
                        path.display(),
                        out.len(),
                        lang_count
                    ),
                );
                path
            } else {
                source
            }
        } else {
            // Новое имя пака: создаём отдельный zip на основе выбранного
            // готового пака; исходный файл остаётся нетронутым.
            let path = if has_lang_out {
                // Если новый пак уже существует с прошлого запуска — обновляем
                // его самого, иначе засеваем из выбранного готового пака.
                let base = if output_path.exists() {
                    output_path.clone()
                } else {
                    source.clone()
                };
                let path = write_resource_pack_from(
                    &base,
                    &output_path,
                    &out,
                    crate::pack::format_for(settings.pack_format),
                )?;
                log_at(
                    tx,
                    LogLevel::Ok,
                    format!(
                        "Собран новый ресурспак: {} (на основе {}) · namespace: {} · строк: {}",
                        path.display(),
                        source.display(),
                        out.len(),
                        lang_count
                    ),
                );
                path
            } else if output_path.exists() {
                output_path.clone()
            } else {
                let path = copy_resource_pack(&source, &output_path)?;
                log_at(
                    tx,
                    LogLevel::Ok,
                    format!(
                        "Новый ресурспак создан копией готового: {} (из {})",
                        path.display(),
                        source.display()
                    ),
                );
                path
            };
            path
        }
    } else {
        let path = if has_lang_out {
            write_resource_pack(
                &out_dir,
                &PackSpec {
                    name: &pack_name,
                    pack_format: settings.pack_format,
                    description: "Русификация модов (mcmod-ru)",
                    namespaces: &out,
                },
            )?
        } else {
            crate::pack::write_pack_skeleton(
                &out_dir,
                &pack_name,
                settings.pack_format,
                "Русификация модов (mcmod-ru)",
            )?
        };
        if has_lang_out {
            log_at(
                tx,
                LogLevel::Ok,
                format!(
                    "Ресурспак собран: {} · namespace: {} · строк: {}",
                    path.display(),
                    out.len(),
                    lang_count
                ),
            );
        }
        path
    };
    // Удаляем ресурспак прошлого запуска, если имя пака или папка вывода сменились.
    // Иначе старые zip с прошлыми названиями остаются в папке: пользователь переводит
    // ещё моды, ждёт обновления имени, а видит старый файл с прежним названием.
    // Учитываем только пакеты, созданные приложением (в т.ч. новый zip на основе
    // готового пака): пак пользователя, обновлённый на месте, не трогаем и в
    // last_pack_path не записываем.
    if !in_place {
        let user_pack = settings.pack_path();
        if let Some(prev) = &settings.last_pack_path {
            let same_dir = prev
                .parent()
                .map(|p| p == out_dir.as_path())
                .unwrap_or(false);
            let is_user_pack = user_pack.as_ref() == Some(prev);
            if prev != &output_path && same_dir && !is_user_pack {
                let _ = std::fs::remove_file(prev);
                let _ = std::fs::remove_file(prev.with_extension("zip.bak"));
                let _ = std::fs::remove_file(prev.with_extension("zip.tmp"));
            }
        }
        settings.last_pack_path = Some(output_path.clone());
    }

    // Страницы книг дописываются в тот же ресурспак после lang-файлов.
    let pack_path = if book_files.is_empty() {
        pack_path
    } else {
        let path = crate::pack::append_entries(&pack_path, &book_files)?;
        log_at(
            tx,
            LogLevel::Ok,
            format!(
                "Книги Patchouli добавлены в ресурспак: {} · страниц: {} · строк: {}",
                path.display(),
                book_pages,
                book_strings
            ),
        );
        path
    };

    if settings.enable_resourcepack {
        let root = settings.instance_root.trim();
        if root.is_empty() {
            log_at(
                tx,
                LogLevel::Warn,
                "«Сразу включить ресурспак» включён, но папка установки игры не задана — пак не будет прописан в options.txt",
            );
        } else {
            let root = PathBuf::from(root);
            let options = root.join("options.txt");
            // options.txt содержит только имена паков из resourcepacks: включать
            // туда пак, лежащий в другой папке, бессмысленно. Сравниваем канонические
            // пути с fallback на лексическое сравнение (папка может не существовать).
            let pack_parent = pack_path.parent();
            let expected_parent = root.join("resourcepacks");
            let same_parent = pack_parent
                .and_then(|p| p.canonicalize().ok())
                .zip(expected_parent.canonicalize().ok())
                .map(|(a, b)| a == b)
                .unwrap_or_else(|| pack_parent == Some(expected_parent.as_path()));
            if !same_parent {
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!(
                        "Пак лежит вне {} — в options.txt не включаю",
                        expected_parent.display()
                    ),
                );
            } else {
                match crate::game::enable_resourcepack(&root, &pack_path) {
                    Ok(()) => log_at(
                        tx,
                        LogLevel::Ok,
                        format!("Ресурспак включён в {}", options.display()),
                    ),
                    Err(err) => log_at(
                        tx,
                        LogLevel::Error,
                        format!("Не удалось включить ресурспак в options.txt: {err:#}"),
                    ),
                }
            }
        }
    }

    let report_path = if report_entries.is_empty()
        && book_misses.is_empty()
        && book_pages == 0
        && book_strings == 0
        && quest_misses.is_empty()
        && quest_strings == 0
    {
        None
    } else {
        let has_entries =
            !report_entries.is_empty() || !book_misses.is_empty() || !quest_misses.is_empty();
        let path = pack_path.with_file_name(format!(
            "{}.translation-report.json",
            pack_path.file_stem().unwrap_or_default().to_string_lossy()
        ));
        let report = serde_json::json!({
            "pack": pack_path,
            "book_pages": book_pages,
            "book_strings": book_strings,
            "entries": report_entries,
            "book_misses": book_misses,
            "quest_keys": quest_keys,
            "quest_strings": quest_strings,
            "quest_misses": quest_misses,
        });
        match serde_json::to_string_pretty(&report) {
            Ok(text) => match std::fs::write(&path, text) {
                Ok(()) => {
                    if has_entries {
                        log(tx, format!("Отчёт о пропусках: {}", path.display()));
                    } else {
                        log(tx, format!("Отчёт: {}", path.display()));
                    }
                    Some(path)
                }
                Err(err) => {
                    log_at(
                        tx,
                        LogLevel::Error,
                        format!("Не удалось сохранить отчёт о пропусках: {err:#}"),
                    );
                    None
                }
            },
            Err(err) => {
                log_at(
                    tx,
                    LogLevel::Error,
                    format!("Не удалось создать отчёт о пропусках: {err:#}"),
                );
                None
            }
        }
    };

    flush_library(library.as_mut(), &mut pending_library, tx);
    // Сжимаем базу после массовых операций.
    if let Some(library) = library.as_mut() {
        let _ = library.vacuum();
    }
    if let Some(library) = library.as_ref() {
        if let Ok(stats) = library.stats() {
            log(
                tx,
                format!(
                    "Библиотека в конце: {} строк ({} global / {} mod, проверенных {})",
                    stats.total, stats.global, stats.mod_entries, stats.reviewed
                ),
            );
        }
    }
    cache.flush();

    Ok(Some(Outcome {
        pack_path,
        translated: translated_now,
        cached: cache_hits,
        library_hits,
        manual_back,
        skipped,
        total,
        untranslated,
        missing,
        broken,
        truncated,
        empty,
        book_pages,
        book_strings,
        book_misses: book_misses.len(),
        quest_keys,
        quest_strings,
        quest_misses: quest_misses.len(),
        report_path,
    }))
}

/// Кэш для текущих настроек — скан использует его, чтобы не обещать
/// «к переводу» строки, которые уже лежат в кэше.
pub fn open_cache(settings: &Settings) -> Cache {
    Cache::open(settings.model())
}

pub(crate) fn miss_label(reason: Miss) -> &'static str {
    match reason {
        Miss::Absent => "нет в ответе",
        Miss::Broken => "битые маркеры",
        Miss::Truncated => "обрыв перевода",
        Miss::Empty => "пустой ответ",
        Miss::Untranslated => "осталось на исходном языке",
        Miss::LineBreaks => "сбиты переводы строк",
    }
}

pub(crate) fn short(text: &str) -> String {
    let short: String = text.chars().take(48).collect();
    if text.chars().count() > 48 {
        format!("{short}…")
    } else {
        short
    }
}

/// Ограничение по символам на один запрос. Раньше было жёстко 4200 символов,
/// из-за чего при «Строк в запросе = 60» батчи всё равно резались примерно
/// по 20 длинных строк. Теперь бюджет растёт вместе с настройкой (210 символов
/// на строку, но не меньше прежних 4200 для 20 строк).
pub(crate) fn batch_char_budget(batch_size: usize) -> usize {
    const CHARS_PER_LINE: usize = 210;
    const MIN_CHAR_BUDGET: usize = 4200;
    batch_size
        .max(1)
        .saturating_mul(CHARS_PER_LINE)
        .max(MIN_CHAR_BUDGET)
}

/// Совпадает ли желаемое имя пака с именем файла выбранного готового пака.
/// Сравниваем и «сырое» имя (файл пользователя мог называться с символами,
/// которые мы бы заменили при сборке нового zip), и безопасное имя файла.
pub(crate) fn pack_name_matches_path(path: &std::path::Path, pack_name: &str) -> bool {
    let Some(stem) = path.file_stem() else {
        return false;
    };
    let stem = stem.to_string_lossy().to_lowercase();
    let raw = pack_name.trim().to_lowercase();
    if raw.is_empty() {
        return false;
    }
    stem == raw || stem == pack_file_name(pack_name).to_lowercase()
}

pub(crate) fn make_batches(
    queue: &[String],
    batch_size: usize,
    char_budget: usize,
) -> Vec<Vec<usize>> {
    let mut batches = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut current_chars = 0usize;
    for (idx, text) in queue.iter().enumerate() {
        let len = text.chars().count();
        if !current.is_empty() && (current.len() >= batch_size || current_chars + len > char_budget)
        {
            batches.push(std::mem::take(&mut current));
            current_chars = 0;
        }
        current.push(idx);
        current_chars += len;
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

/// Тип текста для промпта и проверки ответа.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptKind {
    /// Обычные строки интерфейса.
    Plain,
    /// Страницы книг Patchouli: перевод не длиннее оригинала, число `\n` совпадает.
    Book,
    /// Строки квестов FTB Quests: маркеры, цветовые коды и переносы строк.
    Quest,
}

fn build_prompt(strings: &[String], book: bool) -> String {
    build_prompt_kind(
        strings,
        if book {
            PromptKind::Book
        } else {
            PromptKind::Plain
        },
    )
}

fn build_prompt_kind(strings: &[String], kind: PromptKind) -> String {
    let mut map = serde_json::Map::new();
    for (index, text) in strings.iter().enumerate() {
        map.insert(index.to_string(), serde_json::Value::String(text.clone()));
    }
    let payload =
        serde_json::to_string(&serde_json::Value::Object(map)).unwrap_or_else(|_| "{}".into());
    let mut prompt = format!(
        "Переведи на русский значения этого JSON-объекта. Ключи — номера строк, их не трогай. \
         Это строки интерфейса модов Minecraft. Верни JSON-объект с теми же ключами и русскими значениями.\n\n{payload}"
    );
    match kind {
        PromptKind::Plain => {}
        PromptKind::Book => prompt.push_str(
            "\n\nЭто строки из книги Patchouli. Дополнительные правила:\n\
             - Сохраняй маркеры [[0]], [[1]] и т.п. без изменений и не меняй их порядок.\n\
             - Перевод не должен быть длиннее оригинала: слишком длинный текст страницы Patchouli обрезается.",
        ),
        PromptKind::Quest => prompt.push_str(
            "\n\nЭто строки квестов FTB Quests. Дополнительные правила:\n\
             - Сохраняй маркеры [[0]], [[1]] и т.п. без изменений и не меняй их порядок.\n\
             - В маркерах спрятаны цветовые коды (&6, &l…), переносы строк и служебные вставки ({image:...}, {@pagebreak} и т.п.) — не переводи их и не добавляй новых.\n\
             - Сохраняй число переносов строк; не переводи названия модов и имена собственные, если это бренды.",
        ),
    }
    prompt
}

/// Почему строка не получила перевод.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// Модель не вернула ключ.
    Absent,
    /// Перевод потерял или выдумал маркеры `[[n]]`.
    Broken,
    /// Пустое значение.
    Empty,
    /// Модель вернула исходник без перевода.
    Untranslated,
    /// Перевод оборван: хвостовой пробел, потерянные цифры, висячий предлог.
    Truncated,
    /// В книге не совпало число переводов строк (`\n`).
    LineBreaks,
}

/// Проверяет один ответ модели: маркеры, пустоту и качество перевода.
/// Для книг (`book = true`) дополнительно требует совпадения числа `\n`.
pub(crate) fn judge(
    slot: Option<String>,
    source: &str,
    tokens: &[String],
    book: bool,
) -> Result<String, Miss> {
    judge_kind(
        slot,
        source,
        tokens,
        if book {
            PromptKind::Book
        } else {
            PromptKind::Plain
        },
    )
}

/// То же, что `judge`, с явным типом текста: книги и квесты требуют
/// совпадения числа переводов строк.
pub(crate) fn judge_kind(
    slot: Option<String>,
    source: &str,
    tokens: &[String],
    kind: PromptKind,
) -> Result<String, Miss> {
    let text = slot.ok_or(Miss::Absent)?;
    let restored = restore(&text, tokens).ok_or(Miss::Broken)?;
    // Цветовые коды `§x` не входят в маркеры: переносим их из исходника.
    let restored = restore_formatting(source, &restored);
    if restored.trim().is_empty() {
        return Err(Miss::Empty);
    }
    if !tokens_balanced(source, &restored) {
        return Err(Miss::Broken);
    }
    if matches!(kind, PromptKind::Book | PromptKind::Quest)
        && source.matches('\n').count() != restored.matches('\n').count()
    {
        return Err(Miss::LineBreaks);
    }
    if !validate_translation(source, &restored) {
        return Err(Miss::Untranslated);
    }
    if has_token_artifacts(&restored) || looks_truncated(source, &restored) {
        return Err(Miss::Truncated);
    }
    Ok(restored)
}

/// Переводит набор строк одним запросом. Возвращает результат для каждой строки.
/// `hint` — дополнительная подсказка, добавляемая в начало промпта (например
/// «переведи, это не бренд» для повторного Attempt строк, оставшихся на латинице).
/// `book` включает правила и проверку переводов строк для книг Patchouli.
/// Транзиентные сетевые ошибки повторяются здесь же, чтобы книги и дозапросы
/// lang получали одинаковое поведение без копирования retry-логики.
pub(crate) fn request_many(
    translator: &Translator,
    sources: &[String],
    hint: Option<&str>,
    book: bool,
    tx: &Sender<Event>,
) -> Vec<Result<String, Miss>> {
    request_many_ex(
        translator,
        sources,
        hint,
        if book {
            PromptKind::Book
        } else {
            PromptKind::Plain
        },
        tx,
    )
}

/// Как `request_many`, но с явным типом текста (обычный, книга, квест).
pub(crate) fn request_many_ex(
    translator: &Translator,
    sources: &[String],
    hint: Option<&str>,
    kind: PromptKind,
    tx: &Sender<Event>,
) -> Vec<Result<String, Miss>> {
    let protected: Vec<(String, Vec<String>)> = sources.iter().map(|s| protect(s)).collect();
    let payload: Vec<String> = protected.iter().map(|p| p.0.clone()).collect();
    let prompt = match hint {
        Some(h) => format!("{h}\n\n{}", build_prompt_kind(&payload, kind)),
        None => build_prompt_kind(&payload, kind),
    };
    let schema = response_schema(payload.len());
    let mut raw = None;
    let mut last_error: Option<String> = None;
    for attempt in 0..=2u64 {
        match translator.complete(&prompt, Some(&schema)) {
            Ok(value) => {
                raw = Some(value);
                break;
            }
            Err(err) => {
                let api = err.downcast_ref::<crate::providers::ApiError>();
                // 401/404 и прочие 4xx повтором не лечатся, 429 — лечится.
                let fatal = api.is_some_and(|e| (400..500).contains(&e.status) && e.status != 429);
                if fatal || attempt == 2 {
                    last_error = Some(format!("{err:#}"));
                    break;
                }
                let delay = api
                    .and_then(|e| e.retry_after)
                    .unwrap_or(2u64 << attempt)
                    .min(60);
                log_at(
                    tx,
                    LogLevel::Warn,
                    format!("Ошибка запроса перевода: {err:#} — повтор через {delay} с"),
                );
                std::thread::sleep(std::time::Duration::from_secs(delay));
            }
        }
    }
    let Some(raw) = raw else {
        if let Some(err) = last_error {
            log_at(
                tx,
                LogLevel::Warn,
                format!("Запрос перевода не удался: {err}"),
            );
        }
        return vec![Err(Miss::Absent); sources.len()];
    };
    let parsed = parse_translations(&raw, &payload);
    parsed
        .into_iter()
        .enumerate()
        .map(|(index, slot)| judge_kind(slot, &sources[index], &protected[index].1, kind))
        .collect()
}

/// JSON-схема ответа: объект ровно с ключами `0..count`, каждый — строка.
/// `additionalProperties: false` не даёт модели придумывать лишние ключи,
/// поэтому она не может пропустить нужный ключ.
fn response_schema(count: usize) -> serde_json::Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::with_capacity(count);
    for index in 0..count {
        let key = index.to_string();
        properties.insert(key.clone(), serde_json::json!({ "type": "string" }));
        required.push(serde_json::Value::String(key));
    }
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_salt_keeps_empty_glossary_compat() {
        assert_eq!(cache_salt("model"), "model|v2|");
        assert_ne!(cache_salt("model-a"), cache_salt("model-b"));
    }

    #[test]
    fn batch_char_budget_grows_with_batch_size() {
        assert_eq!(batch_char_budget(1), 4200);
        assert_eq!(batch_char_budget(20), 4200);
        assert_eq!(batch_char_budget(60), 12600);
        assert_eq!(batch_char_budget(80), 16800);
    }

    #[test]
    fn sixty_long_lines_fit_one_batch_with_scaled_budget() {
        // 60 строк по 200 символов = 12 000 символов: старый жёсткий бюджет 4200
        // резал их на части, новый бюджет для 60 строк — одна полная пачка.
        let lines: Vec<String> = (0..60)
            .map(|index| format!("{index:02} {}", "x".repeat(197)))
            .collect();
        assert_eq!(lines[0].chars().count(), 200);
        assert!(make_batches(&lines, 60, 4200).len() > 1);
        let batches = make_batches(&lines, 60, batch_char_budget(60));
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), 60);
    }

    #[test]
    fn single_line_longer_than_budget_stays_whole() {
        let lines = vec!["a".repeat(20_000), "b".repeat(10)];
        let batches = make_batches(&lines, 60, batch_char_budget(60));
        assert_eq!(batches, vec![vec![0], vec![1]]);
    }

    #[test]
    fn pack_name_matches_existing_stem_case_insensitively() {
        let path = std::path::Path::new("D:\\out\\Мой пак.zip");
        assert!(pack_name_matches_path(path, "Мой пак"));
        assert!(pack_name_matches_path(path, "  МОЙ ПАК  "));
        assert!(!pack_name_matches_path(path, "Мой пак 2.0"));
        assert!(!pack_name_matches_path(path, ""));
        // Безопасное имя файла (с заменой недопустимых символов) тоже совпадает.
        assert!(pack_name_matches_path(
            std::path::Path::new("a_b.zip"),
            "a/b"
        ));
        assert!(!pack_name_matches_path(
            std::path::Path::new("a_b.zip"),
            "a/b 2"
        ));
    }

    fn cache_with(entries: &[(&str, &str)]) -> Cache {
        let mut cache = Cache {
            path: std::env::temp_dir()
                .join(format!("mcmod-cache-test-{}.json", std::process::id())),
            entries: HashMap::new(),
            dirty: false,
            model_salt: cache_salt("test-model"),
        };
        for (source, target) in entries {
            cache.put(source, target);
        }
        cache
    }

    #[test]
    fn judge_restores_colors_and_strips_invented_markers() {
        let (_, tokens) = protect("§7Charging Time (2:00)");
        assert!(tokens.is_empty());
        assert_eq!(
            judge(
                Some("Время зарядки (2:00)".into()),
                "§7Charging Time (2:00)",
                &tokens,
                false
            ),
            Ok("§7Время зарядки (2:00)".to_string())
        );

        let source =
            "Every how many ticks the effect tries to drop an egg or feather. 20 ticks = 1 second.";
        let (_, tokens) = protect(source);
        assert_eq!(
            judge(
                Some("Каждые [[0]] тактов эффект пытается сбросить яйцо или перо. 20 тактов = 1 секунда.".into()),
                source,
                &tokens,
                false
            ),
            Ok("Каждые тактов эффект пытается сбросить яйцо или перо. 20 тактов = 1 секунда.".to_string())
        );
    }

    #[test]
    fn judge_accepts_percent_chance_and_rejects_truncation() {
        let source = "25% chance of an extra portion from Cooking Pan and Cooking Pot";
        let (_, tokens) = protect(source);
        assert!(tokens.is_empty());
        assert_eq!(
            judge(
                Some("25% шанс дополнительной порции из сковороды и кастрюли".into()),
                source,
                &tokens,
                false
            ),
            Ok("25% шанс дополнительной порции из сковороды и кастрюли".to_string())
        );

        let source = "Increase esoteric edge damage by 5 percent.";
        let (_, tokens) = protect(source);
        assert_eq!(
            judge(Some("Увеличьте урон от ".into()), source, &tokens, false),
            Err(Miss::Truncated)
        );
    }

    #[test]
    fn judge_book_rejects_changed_line_breaks() {
        let source = "First line.\nSecond line.";
        let (_, tokens) = protect(source);
        assert_eq!(
            judge(
                Some("Первая строка.\nВторая строка.".into()),
                source,
                &tokens,
                true
            ),
            Ok("Первая строка.\nВторая строка.".to_string())
        );
        assert_eq!(
            judge(
                Some("Первая строка. Вторая строка.".into()),
                source,
                &tokens,
                true
            ),
            Err(Miss::LineBreaks)
        );
        // В обычном lang-режиме переносы не требуются.
        assert!(
            judge(
                Some("Первая строка. Вторая строка.".into()),
                source,
                &tokens,
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn prune_dead_keys_removes_orphans_and_keeps_valid() {
        let mut cache = cache_with(&[("keep me", "оставь меня"), ("drop me", "убери меня")]);
        cache.prune_dead_keys(&["keep me".to_string()]);
        assert!(cache.get("keep me").is_some());
        assert!(cache.get("drop me").is_none());
    }

    #[test]
    fn cache_and_resolve_reject_old_corruption_and_restore_colors() {
        let bad_source = "Sheep have a 50% chance to instantly regrow their wool.";
        let bad_target = "Овцы имеют 50% c% шанс мгновенно отрастить свою шерсть.";
        let cache = cache_with(&[
            (bad_source, bad_target),
            (
                "Increase esoteric edge damage by 5 percent.",
                "Увеличьте урон от ",
            ),
            ("§7Charging Time (2:00)", "Время зарядки (2:00)"),
        ]);
        assert!(cache.get_valid(bad_source).is_none());
        assert!(
            cache
                .get_valid("Increase esoteric edge damage by 5 percent.")
                .is_none()
        );

        let resolved = resolve_translation(
            None,
            &cache,
            "§7Charging Time (2:00)",
            None,
            None,
            None,
            LibraryMode::Auto,
        )
        .map(|(_, value)| value);
        assert_eq!(resolved.as_deref(), Some("§7Время зарядки (2:00)"));
    }
}
