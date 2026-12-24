//! Постоянная библиотека переводов (translation memory) en→ru.
//!
//! SQLite-база с двумя пространствами ключей:
//! * global — перевод по исходному тексту, переиспользуется между модами;
//! * mod — перевод для конкретного мода/namespace/key, имеет приоритет, если он
//!   относится к этому моду.
//!
//! Записи хранят provenance (модель, промпт, глоссарий, origin, reviewed), чтобы
//! можно было выбирать не только по тексту, но и по доверию. Записи валидируются
//! при записи и повторно при чтении: плейсхолдеры не должны теряться, а английский
//! не должен просачиваться как «перевод».

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::providers::translation_valid;
use crate::settings::{LibraryMode, Settings};

pub const SCHEMA_VERSION: i32 = 1;
const SOURCE_LANG: &str = "en";
const TARGET_LANG: &str = "ru";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Model,
    Mod,
    Pack,
    Manual,
    Import,
    Retain,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Origin::Model => "model",
            Origin::Mod => "mod",
            Origin::Pack => "pack",
            Origin::Manual => "manual",
            Origin::Import => "import",
            Origin::Retain => "retain",
        }
    }

    fn from_str(value: &str) -> Self {
        match value {
            "mod" => Origin::Mod,
            "pack" => Origin::Pack,
            "manual" => Origin::Manual,
            "import" => Origin::Import,
            "retain" => Origin::Retain,
            _ => Origin::Model,
        }
    }

    /// Высший приоритет — ручные/проверенные, затем mod/pack, затем машинные.
    fn trust_rank(self) -> i32 {
        match self {
            Origin::Manual => 4,
            Origin::Retain => 3,
            Origin::Mod | Origin::Pack => 2,
            Origin::Model | Origin::Import => 1,
        }
    }

    fn is_reviewed(self) -> bool {
        matches!(self, Origin::Manual | Origin::Retain)
    }

    fn is_trusted(self) -> bool {
        matches!(
            self,
            Origin::Manual | Origin::Retain | Origin::Mod | Origin::Pack
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Global,
    Mod,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub target_text: String,
    pub origin: Origin,
    pub trust_rank: i32,
    pub reviewed: bool,
    pub scope: Scope,
    #[allow(dead_code)]
    pub model: Option<String>,
    #[allow(dead_code)]
    pub prompt_version: Option<String>,
    #[allow(dead_code)]
    pub glossary_hash: Option<String>,
    pub updated_at: i64,
}

impl Entry {
    fn is_trusted(&self) -> bool {
        self.origin.is_trusted()
    }
}

#[derive(Clone, Debug)]
pub struct GlobalInput {
    pub source: String,
    pub target: String,
    pub origin: Origin,
    pub model: Option<String>,
    pub prompt_version: Option<String>,
    pub glossary_hash: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ModInput {
    pub mod_id: String,
    pub mod_name: String,
    pub namespace: String,
    pub key: String,
    pub source: String,
    pub target: String,
    pub origin: Origin,
    pub model: Option<String>,
    pub prompt_version: Option<String>,
    pub glossary_hash: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LibraryStats {
    pub path: PathBuf,
    pub total: usize,
    pub global: usize,
    pub mod_entries: usize,
    pub reviewed: usize,
    pub by_origin: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, Default)]
pub struct MigrationReport {
    pub imported: usize,
    pub skipped_existing: usize,
    pub not_found: usize,
    pub rejected: usize,
}

#[derive(Clone, Debug, Default)]
pub struct ImportReport {
    pub written: usize,
    pub skipped: usize,
    pub rejected: usize,
}

struct Candidate {
    entry: Entry,
    exact_key: bool,
    mod_id: Option<String>,
    scope: Scope,
}

pub struct Library {
    conn: Connection,
    path: PathBuf,
}

impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("не удалось создать папку библиотеки {}", parent.display())
            })?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("не удалось открыть библиотеку {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .context("не удалось включить WAL для библиотеки")?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .context("не удалось настроить synchronous библиотеки")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .context("не удалось настроить busy_timeout библиотеки")?;
        ensure_schema(&conn)?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Открывает существующую библиотеку только для чтения. Если файла нет или
    /// схема не совпадает с текущей, возвращает `Ok(None)` — вызывающий может
    /// продолжить без библиотеки.
    pub fn open_read(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("не удалось открыть библиотеку {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .context("не удалось настроить busy_timeout библиотеки")?;
        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or(0);
        if version != SCHEMA_VERSION {
            return Ok(None);
        }
        Ok(Some(Self {
            conn,
            path: path.to_path_buf(),
        }))
    }

    pub fn stats(&self) -> Result<LibraryStats> {
        let total: usize = self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM global_entries) + (SELECT COUNT(*) FROM mod_entries)",
            [],
            |row| row.get(0),
        )?;
        let global: usize =
            self.conn
                .query_row("SELECT COUNT(*) FROM global_entries", [], |row| row.get(0))?;
        let mod_entries: usize =
            self.conn
                .query_row("SELECT COUNT(*) FROM mod_entries", [], |row| row.get(0))?;
        let reviewed: usize = self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM global_entries WHERE reviewed = 1) \
             + (SELECT COUNT(*) FROM mod_entries WHERE reviewed = 1)",
            [],
            |row| row.get(0),
        )?;

        let mut by_origin: BTreeMap<String, usize> = BTreeMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT origin, COUNT(*) FROM (
                SELECT origin FROM global_entries
                UNION ALL
                SELECT origin FROM mod_entries
             ) GROUP BY origin",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?))
        })?;
        for row in rows {
            let (origin, count) = row?;
            by_origin.insert(origin, count);
        }

        Ok(LibraryStats {
            path: self.path.clone(),
            total,
            global,
            mod_entries,
            reviewed,
            by_origin,
        })
    }

    /// Ищет перевод. `mod_id/namespace/key` позволяют выбрать mod-scoped запись;
    /// если они не заданы, ищется только global.
    pub fn lookup_valid(
        &mut self,
        source: &str,
        mod_id: Option<&str>,
        namespace: Option<&str>,
        key: Option<&str>,
        mode: LibraryMode,
    ) -> Option<Entry> {
        let hash = source_hash(source);
        let mut candidates: Vec<Candidate> = Vec::new();

        if let Some(mod_id) = mod_id {
            if let (Some(namespace), Some(key)) = (namespace, key) {
                if let Some(entry) = self.get_mod_exact(mod_id, namespace, key, &hash) {
                    candidates.push(Candidate {
                        entry,
                        exact_key: true,
                        mod_id: Some(mod_id.to_string()),
                        scope: Scope::Mod,
                    });
                }
            }
            if let Some(entry) = self.get_mod_source(mod_id, &hash) {
                candidates.push(Candidate {
                    entry,
                    exact_key: false,
                    mod_id: Some(mod_id.to_string()),
                    scope: Scope::Mod,
                });
            }
        }
        if let Some(entry) = self.get_global(&hash) {
            candidates.push(Candidate {
                entry,
                exact_key: false,
                mod_id: None,
                scope: Scope::Global,
            });
        }

        let mut best: Option<Candidate> = None;
        for candidate in candidates {
            if !entry_is_usable(source, &candidate.entry, mode) {
                continue;
            }
            let score = candidate_score(&candidate);
            if best
                .as_ref()
                .map_or(true, |current| score > candidate_score(current))
            {
                best = Some(candidate);
            }
        }

        if let Some(candidate) = best {
            let entry = candidate.entry.clone();
            let now = now_ts();
            // Записываем попадание: инкрементируем use_count и обновляем last_used_at.
            match candidate.scope {
                Scope::Global => {
                    let _ = self.conn.execute(
                        "UPDATE global_entries \
                         SET use_count = use_count + 1, last_used_at = ?1 \
                         WHERE source_hash = ?2 AND source_lang = ?3 AND target_lang = ?4",
                        params![now, &hash, SOURCE_LANG, TARGET_LANG],
                    );
                }
                Scope::Mod => {
                    if let Some(ref mid) = candidate.mod_id {
                        let _ = self.conn.execute(
                            "UPDATE mod_entries \
                             SET use_count = use_count + 1, last_used_at = ?1 \
                             WHERE source_hash = ?2 AND mod_id = ?3 AND source_lang = ?4 AND target_lang = ?5",
                            params![now, &hash, mid, SOURCE_LANG, TARGET_LANG],
                        );
                    }
                }
            }
            Some(entry)
        } else {
            None
        }
    }

    pub fn put_global_batch(&mut self, entries: &[GlobalInput]) -> Result<(usize, usize, usize)> {
        if entries.is_empty() {
            return Ok((0, 0, 0));
        }
        let tx = self.conn.transaction()?;
        let mut written = 0usize;
        let mut skipped = 0usize;
        let mut rejected = 0usize;

        for entry in entries {
            if !valid_input(&entry.source, &entry.target, entry.origin) {
                rejected += 1;
                continue;
            }
            let hash = source_hash(&entry.source);
            let now = now_ts();
            let changed = tx.execute(
                "INSERT INTO global_entries \
                 (source_hash, source_lang, target_lang, source_text, target_text, \
                  origin, trust_rank, reviewed, model, prompt_version, glossary_hash, \
                  created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
                 ON CONFLICT(source_lang, target_lang, source_hash) DO UPDATE SET \
                     source_text = excluded.source_text, \
                     target_text = excluded.target_text, \
                     origin = excluded.origin, \
                     trust_rank = excluded.trust_rank, \
                     reviewed = excluded.reviewed, \
                     model = excluded.model, \
                     prompt_version = excluded.prompt_version, \
                     glossary_hash = excluded.glossary_hash, \
                     updated_at = excluded.updated_at \
                 WHERE excluded.trust_rank > global_entries.trust_rank \
                    OR (excluded.trust_rank = global_entries.trust_rank \
                        AND (excluded.model IS NOT global_entries.model \
                             OR excluded.prompt_version IS NOT global_entries.prompt_version))",
                params![
                    hash,
                    SOURCE_LANG,
                    TARGET_LANG,
                    entry.source,
                    entry.target,
                    entry.origin.as_str(),
                    entry.origin.trust_rank(),
                    entry.origin.is_reviewed(),
                    entry.model.as_deref(),
                    entry.prompt_version.as_deref(),
                    entry.glossary_hash.as_deref(),
                    now,
                    now,
                ],
            )?;
            if changed == 1 {
                written += 1;
            } else {
                skipped += 1;
            }
        }

        tx.commit()?;
        Ok((written, skipped, rejected))
    }

    pub fn put_mod_batch(&mut self, entries: &[ModInput]) -> Result<(usize, usize, usize)> {
        if entries.is_empty() {
            return Ok((0, 0, 0));
        }
        let tx = self.conn.transaction()?;
        let mut written = 0usize;
        let mut skipped = 0usize;
        let mut rejected = 0usize;

        for entry in entries {
            if !valid_input(&entry.source, &entry.target, entry.origin) {
                rejected += 1;
                continue;
            }
            let hash = source_hash(&entry.source);
            let now = now_ts();
            let changed = tx.execute(
                "INSERT INTO mod_entries \
                 (source_hash, source_lang, target_lang, source_text, target_text, \
                  mod_id, mod_name, namespace, item_key, origin, trust_rank, reviewed, \
                  model, prompt_version, glossary_hash, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
                 ON CONFLICT(mod_id, namespace, item_key, source_lang, target_lang, source_hash) \
                 DO UPDATE SET \
                     source_text = excluded.source_text, \
                     target_text = excluded.target_text, \
                     origin = excluded.origin, \
                     trust_rank = excluded.trust_rank, \
                     reviewed = excluded.reviewed, \
                     model = excluded.model, \
                     prompt_version = excluded.prompt_version, \
                     glossary_hash = excluded.glossary_hash, \
                     updated_at = excluded.updated_at \
                 WHERE excluded.trust_rank > mod_entries.trust_rank \
                    OR (excluded.trust_rank = mod_entries.trust_rank \
                        AND (excluded.model IS NOT mod_entries.model \
                             OR excluded.prompt_version IS NOT mod_entries.prompt_version))",
                params![
                    hash,
                    SOURCE_LANG,
                    TARGET_LANG,
                    entry.source,
                    entry.target,
                    entry.mod_id,
                    entry.mod_name,
                    entry.namespace,
                    entry.key,
                    entry.origin.as_str(),
                    entry.origin.trust_rank(),
                    entry.origin.is_reviewed(),
                    entry.model.as_deref(),
                    entry.prompt_version.as_deref(),
                    entry.glossary_hash.as_deref(),
                    now,
                    now,
                ],
            )?;
            if changed == 1 {
                written += 1;
            } else {
                skipped += 1;
            }
        }

        tx.commit()?;
        Ok((written, skipped, rejected))
    }

    /// Засевает mod-scoped записи из `ru_ru`/пака. Пары `(key, source, target)`.
    /// Пустые и идентичные источнику пары пропускаются.
    pub fn harvest_mod(
        &mut self,
        mod_id: &str,
        mod_name: &str,
        namespace: &str,
        entries: &[(String, String, String)],
        origin: Origin,
    ) -> Result<(usize, usize, usize)> {
        let inputs: Vec<ModInput> = entries
            .iter()
            .filter_map(|(key, source, target)| {
                if target.trim().is_empty() || target == source {
                    return None;
                }
                Some(ModInput {
                    mod_id: mod_id.to_string(),
                    mod_name: mod_name.to_string(),
                    namespace: namespace.to_string(),
                    key: key.clone(),
                    source: source.clone(),
                    target: target.clone(),
                    origin,
                    model: None,
                    prompt_version: None,
                    glossary_hash: None,
                })
            })
            .collect();
        self.put_mod_batch(&inputs)
    }

    pub fn export<P: AsRef<Path>>(&self, path: P) -> Result<usize> {
        let file = File::create(path.as_ref()).with_context(|| {
            format!(
                "не удалось создать файл экспорта {}",
                path.as_ref().display()
            )
        })?;
        let mut writer = BufWriter::new(file);
        let mut count = 0usize;

        {
            let mut stmt = self.conn.prepare(
                "SELECT source_hash, source_text, target_text, origin, trust_rank, reviewed, \
                        model, prompt_version, glossary_hash, updated_at \
                 FROM global_entries ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(ExportEntry {
                    source_hash: row.get(0)?,
                    source_lang: SOURCE_LANG.to_string(),
                    target_lang: TARGET_LANG.to_string(),
                    source_text: row.get(1)?,
                    target_text: row.get(2)?,
                    scope: "global".to_string(),
                    origin: row.get::<_, String>(3)?,
                    trust_rank: row.get(4)?,
                    reviewed: row.get(5)?,
                    model: row.get(6)?,
                    prompt_version: row.get(7)?,
                    glossary_hash: row.get(8)?,
                    mod_id: None,
                    mod_name: None,
                    namespace: None,
                    item_key: None,
                    updated_at: row.get(9)?,
                })
            })?;
            for row in rows {
                let entry = row?;
                writeln!(writer, "{}", serde_json::to_string(&entry)?)
                    .context("не удалось записать экспорт библиотеки")?;
                count += 1;
            }
        }

        {
            let mut stmt = self.conn.prepare(
                "SELECT source_hash, source_text, target_text, origin, trust_rank, reviewed, \
                        model, prompt_version, glossary_hash, mod_id, mod_name, namespace, item_key, updated_at \
                 FROM mod_entries ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(ExportEntry {
                    source_hash: row.get(0)?,
                    source_lang: SOURCE_LANG.to_string(),
                    target_lang: TARGET_LANG.to_string(),
                    source_text: row.get(1)?,
                    target_text: row.get(2)?,
                    scope: "mod".to_string(),
                    origin: row.get::<_, String>(3)?,
                    trust_rank: row.get(4)?,
                    reviewed: row.get(5)?,
                    model: row.get(6)?,
                    prompt_version: row.get(7)?,
                    glossary_hash: row.get(8)?,
                    mod_id: row.get(9)?,
                    mod_name: row.get(10)?,
                    namespace: row.get(11)?,
                    item_key: row.get(12)?,
                    updated_at: row.get(13)?,
                })
            })?;
            for row in rows {
                let entry = row?;
                writeln!(writer, "{}", serde_json::to_string(&entry)?)
                    .context("не удалось записать экспорт библиотеки")?;
                count += 1;
            }
        }

        writer.flush()?;
        Ok(count)
    }

    pub fn import(&mut self, path: &Path) -> Result<ImportReport> {
        let file = File::open(path)
            .with_context(|| format!("не удалось открыть импорт библиотеки {}", path.display()))?;
        let reader = BufReader::new(file);
        let mut globals = Vec::new();
        let mut mods = Vec::new();

        for (index, line) in reader.lines().enumerate() {
            let line = line?;
            let line = if index == 0 {
                line.strip_prefix('\u{feff}').unwrap_or(&line)
            } else {
                &line
            };
            if line.trim().is_empty() {
                continue;
            }
            let entry: ExportEntry = serde_json::from_str(&line).with_context(|| {
                format!("некорректная строка {} в {}", index + 1, path.display())
            })?;
            let scope = entry.scope.clone();
            let origin = entry.origin.clone();
            match scope.as_str() {
                "global" => globals.push(GlobalInput {
                    source: entry.source_text,
                    target: entry.target_text,
                    origin: Origin::from_str(&origin),
                    model: entry.model,
                    prompt_version: entry.prompt_version,
                    glossary_hash: entry.glossary_hash,
                }),
                "mod" => mods.push(ModInput {
                    mod_id: entry
                        .mod_id
                        .ok_or_else(|| anyhow::anyhow!("в строке импорта нет mod_id"))?,
                    mod_name: entry.mod_name.unwrap_or_default(),
                    namespace: entry
                        .namespace
                        .ok_or_else(|| anyhow::anyhow!("в строке импорта нет namespace"))?,
                    key: entry
                        .item_key
                        .ok_or_else(|| anyhow::anyhow!("в строке импорта нет item_key"))?,
                    source: entry.source_text,
                    target: entry.target_text,
                    origin: Origin::from_str(&origin),
                    model: entry.model,
                    prompt_version: entry.prompt_version,
                    glossary_hash: entry.glossary_hash,
                }),
                other => bail!("неизвестная область импорта: {other}"),
            }
        }

        let (global_written, global_skipped, global_rejected) = self.put_global_batch(&globals)?;
        let (mod_written, mod_skipped, mod_rejected) = self.put_mod_batch(&mods)?;
        Ok(ImportReport {
            written: global_written + mod_written,
            skipped: global_skipped + mod_skipped,
            rejected: global_rejected + mod_rejected,
        })
    }

    /// Одноразовый перенос старого `translations.json` в библиотеку.
    ///
    /// Старый формат: `{"entries": {sha256(model_salt + "\0" + source): translation}}`.
    /// Источники нужно перечислить (например, из просканированных модов), иначе
    /// обратно получить ключ невозможно. Импортируются только совпадения по текущему
    /// model/prompt; записи с пониженным доверием не перетирают лучшие.
    pub fn migrate_legacy_cache(
        &mut self,
        cache_path: &Path,
        sources: &[String],
        model: &str,
        prompt_version: &str,
    ) -> Result<MigrationReport> {
        let mut report = MigrationReport::default();
        let Ok(mut bytes) = fs::read(cache_path) else {
            return Ok(report);
        };
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            bytes.drain(..3);
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(report);
        };
        let Some(entries) = value.get("entries").and_then(|v| v.as_object()) else {
            return Ok(report);
        };

        // Хвостовой `|` — совместимость с ключами старого кэша (пустой глоссарий).
        let salt = format!("{model}|{prompt_version}|");
        let mut inputs = Vec::new();
        for source in sources {
            let key = legacy_key(&salt, source);
            match entries.get(&key).and_then(|value| value.as_str()) {
                Some(target) if !target.trim().is_empty() && target != source => {
                    inputs.push(GlobalInput {
                        source: source.clone(),
                        target: target.to_string(),
                        origin: Origin::Model,
                        model: Some(model.to_string()),
                        prompt_version: Some(prompt_version.to_string()),
                        glossary_hash: None,
                    });
                }
                Some(_) => report.rejected += 1,
                None => report.not_found += 1,
            }
        }

        let (written, skipped, rejected) = self.put_global_batch(&inputs)?;
        report.imported = written;
        report.skipped_existing = skipped;
        report.rejected += rejected;
        Ok(report)
    }

    /// Сжимает базу (VACUUM) — убирает свободные страницы после массовых обновлений.
    pub fn vacuum(&self) -> Result<()> {
        self.conn.execute_batch("VACUUM")?;
        Ok(())
    }
}

pub fn default_path() -> PathBuf {
    crate::settings::config_dir()
        .join("library")
        .join("library.db")
}

pub fn resolve_path(settings: &Settings) -> PathBuf {
    let raw = settings.library_path.trim();
    if raw.is_empty() {
        default_path()
    } else {
        PathBuf::from(raw)
    }
}

pub fn open_read_for_settings(settings: &Settings) -> Option<Library> {
    if !settings.library_enabled {
        return None;
    }
    Library::open_read(&resolve_path(settings)).ok().flatten()
}

fn source_hash(source: &str) -> String {
    sha256_hex(source.as_bytes())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Ключ старого кэша: SHA256(model_salt + "\0" + source).
pub fn legacy_key(salt: &str, source: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update([0u8]);
    hasher.update(source.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn valid_input(source: &str, target: &str, origin: Origin) -> bool {
    if source.trim().is_empty() || target.trim().is_empty() {
        return false;
    }
    if origin == Origin::Retain {
        return true;
    }
    if target == source {
        return false;
    }
    translation_valid(source, target)
}

fn entry_is_usable(source: &str, entry: &Entry, mode: LibraryMode) -> bool {
    if mode == LibraryMode::Reviewed && !entry.is_trusted() {
        return false;
    }
    if entry.origin == Origin::Retain {
        return !entry.target_text.trim().is_empty();
    }
    translation_valid(source, &entry.target_text)
}

fn candidate_score(candidate: &Candidate) -> (u8, u8, i32, i64) {
    let reviewed = if candidate.entry.reviewed
        || matches!(candidate.entry.origin, Origin::Manual | Origin::Retain)
    {
        1
    } else {
        0
    };
    (
        reviewed,
        if candidate.exact_key { 1 } else { 0 },
        candidate.entry.trust_rank,
        candidate.entry.updated_at,
    )
}

fn ensure_schema(conn: &Connection) -> Result<()> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        bail!(
            "версия схемы библиотеки {version} новее, чем поддерживает эта сборка mcmod-ru ({SCHEMA_VERSION})"
        );
    }
    if version < SCHEMA_VERSION {
        conn.execute_batch(SCHEMA_V1)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    Ok(())
}

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS global_entries (
    id INTEGER PRIMARY KEY,
    source_hash TEXT NOT NULL,
    source_lang TEXT NOT NULL,
    target_lang TEXT NOT NULL,
    source_text TEXT NOT NULL,
    target_text TEXT NOT NULL,
    origin TEXT NOT NULL,
    trust_rank INTEGER NOT NULL,
    reviewed INTEGER NOT NULL,
    model TEXT,
    prompt_version TEXT,
    glossary_hash TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_used_at INTEGER,
    use_count INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_global_unique
    ON global_entries(source_lang, target_lang, source_hash);
CREATE INDEX IF NOT EXISTS idx_global_lookup
    ON global_entries(source_hash, source_lang, target_lang);

CREATE TABLE IF NOT EXISTS mod_entries (
    id INTEGER PRIMARY KEY,
    source_hash TEXT NOT NULL,
    source_lang TEXT NOT NULL,
    target_lang TEXT NOT NULL,
    source_text TEXT NOT NULL,
    target_text TEXT NOT NULL,
    mod_id TEXT NOT NULL,
    mod_name TEXT,
    namespace TEXT NOT NULL,
    item_key TEXT NOT NULL,
    origin TEXT NOT NULL,
    trust_rank INTEGER NOT NULL,
    reviewed INTEGER NOT NULL,
    model TEXT,
    prompt_version TEXT,
    glossary_hash TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_used_at INTEGER,
    use_count INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_mod_unique
    ON mod_entries(mod_id, namespace, item_key, source_lang, target_lang, source_hash);
CREATE INDEX IF NOT EXISTS idx_mod_source
    ON mod_entries(mod_id, source_hash);
"#;

const ENTRY_COLUMNS: &str =
    "target_text, origin, trust_rank, reviewed, model, prompt_version, glossary_hash, updated_at";

impl Library {
    fn row_to_entry(row: &Row<'_>) -> rusqlite::Result<Entry> {
        Ok(Entry {
            target_text: row.get(0)?,
            origin: Origin::from_str(&row.get::<_, String>(1)?),
            trust_rank: row.get(2)?,
            reviewed: row.get(3)?,
            scope: Scope::Global,
            model: row.get(4)?,
            prompt_version: row.get(5)?,
            glossary_hash: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }

    fn get_mod_exact(&self, mod_id: &str, namespace: &str, key: &str, hash: &str) -> Option<Entry> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM mod_entries \
             WHERE mod_id = ?1 AND namespace = ?2 AND item_key = ?3 \
               AND source_hash = ?4 AND source_lang = ?5 AND target_lang = ?6 \
             ORDER BY updated_at DESC LIMIT 1"
        );
        self.conn
            .query_row(
                &sql,
                params![mod_id, namespace, key, hash, SOURCE_LANG, TARGET_LANG],
                Self::row_to_mod_entry,
            )
            .optional()
            .ok()
            .flatten()
    }

    fn get_mod_source(&self, mod_id: &str, hash: &str) -> Option<Entry> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM mod_entries \
             WHERE mod_id = ?1 AND source_hash = ?2 \
               AND source_lang = ?3 AND target_lang = ?4 \
             ORDER BY updated_at DESC LIMIT 1"
        );
        self.conn
            .query_row(
                &sql,
                params![mod_id, hash, SOURCE_LANG, TARGET_LANG],
                Self::row_to_mod_entry,
            )
            .optional()
            .ok()
            .flatten()
    }

    fn get_global(&self, hash: &str) -> Option<Entry> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM global_entries \
             WHERE source_hash = ?1 AND source_lang = ?2 AND target_lang = ?3 \
             ORDER BY updated_at DESC LIMIT 1"
        );
        self.conn
            .query_row(
                &sql,
                params![hash, SOURCE_LANG, TARGET_LANG],
                Self::row_to_entry,
            )
            .optional()
            .ok()
            .flatten()
    }

    fn row_to_mod_entry(row: &Row<'_>) -> rusqlite::Result<Entry> {
        let mut entry = Self::row_to_entry(row)?;
        entry.scope = Scope::Mod;
        Ok(entry)
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct ExportEntry {
    source_hash: String,
    source_lang: String,
    target_lang: String,
    source_text: String,
    target_text: String,
    scope: String,
    origin: String,
    trust_rank: i32,
    reviewed: bool,
    model: Option<String>,
    prompt_version: Option<String>,
    glossary_hash: Option<String>,
    mod_id: Option<String>,
    mod_name: Option<String>,
    namespace: Option<String>,
    item_key: Option<String>,
    updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDb {
        dir: PathBuf,
        lib: Library,
    }

    impl TempDb {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "mcmod-library-{}-{}-{}",
                std::process::id(),
                tag,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("library.db");
            let lib = Library::open(&path).unwrap();
            Self { dir, lib }
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn model_entry(source: &str, target: &str) -> GlobalInput {
        GlobalInput {
            source: source.into(),
            target: target.into(),
            origin: Origin::Model,
            model: Some("test-model".into()),
            prompt_version: Some("v2".into()),
            glossary_hash: None,
        }
    }

    fn manual_entry(source: &str, target: &str) -> GlobalInput {
        GlobalInput {
            source: source.into(),
            target: target.into(),
            origin: Origin::Manual,
            model: None,
            prompt_version: None,
            glossary_hash: None,
        }
    }

    #[test]
    fn manual_global_beats_machine_and_is_not_overwritten() {
        let mut temp = TempDb::new("manual-global");
        let lib = &mut temp.lib;

        assert_eq!(
            lib.put_global_batch(&[model_entry("Hello", "Привет")])
                .unwrap(),
            (1, 0, 0)
        );
        assert_eq!(
            lib.put_global_batch(&[manual_entry("Hello", "Вручную")])
                .unwrap(),
            (1, 0, 0)
        );

        let entry = lib
            .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
            .unwrap();
        assert_eq!(entry.target_text, "Вручную");
        assert!(entry.reviewed);

        let (written, skipped, rejected) = lib
            .put_global_batch(&[model_entry("Hello", "Другой")])
            .unwrap();
        assert_eq!((written, skipped, rejected), (0, 1, 0));
        assert_eq!(
            lib.lookup_valid("Hello", None, None, None, LibraryMode::Auto)
                .unwrap()
                .target_text,
            "Вручную"
        );
    }

    #[test]
    fn mod_specific_beats_global_and_falls_back_by_source() {
        let mut temp = TempDb::new("mod-specific");
        let lib = &mut temp.lib;
        lib.put_global_batch(&[model_entry("Hello", "Глобально")])
            .unwrap();
        lib.put_mod_batch(&[ModInput {
            mod_id: "mod.a".into(),
            mod_name: "Mod A".into(),
            namespace: "ns".into(),
            key: "item.key".into(),
            source: "Hello".into(),
            target: "У мода".into(),
            origin: Origin::Mod,
            model: None,
            prompt_version: None,
            glossary_hash: None,
        }])
        .unwrap();

        let exact = lib
            .lookup_valid(
                "Hello",
                Some("mod.a"),
                Some("ns"),
                Some("item.key"),
                LibraryMode::Auto,
            )
            .unwrap();
        assert_eq!(exact.target_text, "У мода");
        assert_eq!(exact.scope, Scope::Mod);

        let fallback = lib
            .lookup_valid(
                "Hello",
                Some("mod.a"),
                Some("other"),
                Some("other"),
                LibraryMode::Auto,
            )
            .unwrap();
        assert_eq!(fallback.target_text, "У мода");

        let global = lib
            .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
            .unwrap();
        assert_eq!(global.target_text, "Глобально");
    }

    #[test]
    fn reviewed_mode_filters_machine_but_allows_mod_and_pack() {
        let mut temp = TempDb::new("reviewed-mode");
        let lib = &mut temp.lib;
        lib.put_global_batch(&[model_entry("Hello", "Модель")])
            .unwrap();
        assert!(
            lib.lookup_valid("Hello", None, None, None, LibraryMode::Reviewed)
                .is_none()
        );

        lib.put_mod_batch(&[ModInput {
            mod_id: "mod.a".into(),
            mod_name: "Mod A".into(),
            namespace: "ns".into(),
            key: "item.key".into(),
            source: "Hello".into(),
            target: "Из мода".into(),
            origin: Origin::Mod,
            model: None,
            prompt_version: None,
            glossary_hash: None,
        }])
        .unwrap();
        let entry = lib
            .lookup_valid(
                "Hello",
                Some("mod.a"),
                Some("ns"),
                Some("item.key"),
                LibraryMode::Reviewed,
            )
            .unwrap();
        assert_eq!(entry.target_text, "Из мода");
    }

    #[test]
    fn writes_reject_untranslated_and_unbalanced_tokens() {
        let mut temp = TempDb::new("validation");
        let lib = &mut temp.lib;

        let (written, skipped, rejected) = lib
            .put_global_batch(&[model_entry("Hello", "Hello")])
            .unwrap();
        assert_eq!((written, skipped, rejected), (0, 0, 1));

        let (written, skipped, rejected) = lib
            .put_global_batch(&[model_entry("Hello %s", "Привет")])
            .unwrap();
        assert_eq!((written, skipped, rejected), (0, 0, 1));

        // Обрыв и мусор от старой обработки `%` не пишутся в библиотеку.
        let (written, skipped, rejected) = lib
            .put_global_batch(&[model_entry(
                "Increase esoteric edge damage by 5 percent.",
                "Увеличьте урон от ",
            )])
            .unwrap();
        assert_eq!((written, skipped, rejected), (0, 0, 1));

        let (written, skipped, rejected) = lib
            .put_global_batch(&[model_entry(
                "Sheep have a 50% chance to instantly regrow their wool.",
                "Овцы имеют 50% c% шанс мгновенно отрастить свою шерсть.",
            )])
            .unwrap();
        assert_eq!((written, skipped, rejected), (0, 0, 1));

        // Цветовые коды не обязательны для записи: они переносятся из исходника.
        let (written, skipped, rejected) = lib
            .put_global_batch(&[model_entry(
                "§7Charging Time (2:00)",
                "Время зарядки (2:00)",
            )])
            .unwrap();
        assert_eq!((written, skipped, rejected), (1, 0, 0));

        let (written, _, _) = lib
            .put_global_batch(&[GlobalInput {
                origin: Origin::Retain,
                ..model_entry("AE2", "AE2")
            }])
            .unwrap();
        assert_eq!(written, 1);
        assert!(
            lib.lookup_valid("AE2", None, None, None, LibraryMode::Reviewed)
                .is_some()
        );
    }

    #[test]
    fn export_import_round_trip() {
        let mut temp = TempDb::new("export-import");
        let lib = &mut temp.lib;
        lib.put_global_batch(&[model_entry("Hello", "Привет")])
            .unwrap();
        lib.put_mod_batch(&[ModInput {
            mod_id: "mod.a".into(),
            mod_name: "Mod A".into(),
            namespace: "ns".into(),
            key: "item.key".into(),
            source: "Hello".into(),
            target: "У мода".into(),
            origin: Origin::Mod,
            model: None,
            prompt_version: None,
            glossary_hash: None,
        }])
        .unwrap();

        let export_path = temp.dir.join("export.jsonl");
        lib.export(&export_path).unwrap();

        let mut imported = Library::open(&temp.dir.join("imported.db")).unwrap();
        let report = imported.import(&export_path).unwrap();
        assert_eq!(report.written, 2);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.rejected, 0);
        assert_eq!(
            imported
                .lookup_valid(
                    "Hello",
                    Some("mod.a"),
                    Some("ns"),
                    Some("item.key"),
                    LibraryMode::Auto
                )
                .unwrap()
                .target_text,
            "У мода"
        );
        assert_eq!(
            imported
                .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
                .unwrap()
                .target_text,
            "Привет"
        );
    }

    #[test]
    fn import_handles_utf8_bom() {
        let mut temp = TempDb::new("import-bom");
        let lib = &mut temp.lib;
        lib.put_global_batch(&[model_entry("Hello", "Привет")])
            .unwrap();

        let export_path = temp.dir.join("export.jsonl");
        lib.export(&export_path).unwrap();
        let mut contents = fs::read_to_string(&export_path).unwrap();
        contents.insert(0, '\u{feff}');
        fs::write(&export_path, contents).unwrap();

        let mut imported = Library::open(&temp.dir.join("imported.db")).unwrap();
        let report = imported.import(&export_path).unwrap();
        assert_eq!(report.written, 1);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.rejected, 0);
        assert_eq!(
            imported
                .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
                .unwrap()
                .target_text,
            "Привет"
        );
    }

    #[test]
    fn migrates_legacy_cache_by_recomputed_key() {
        let mut temp = TempDb::new("legacy-migration");
        let lib = &mut temp.lib;
        let cache_path = temp.dir.join("translations.json");
        let salt = "test-model|v2|";
        let key = legacy_key(salt, "Hello");
        fs::write(
            &cache_path,
            format!(r#"{{"entries":{{"{key}":"Привет"}}}}"#),
        )
        .unwrap();

        let report = lib
            .migrate_legacy_cache(&cache_path, &["Hello".to_string()], "test-model", "v2")
            .unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(report.not_found, 0);
        assert_eq!(
            lib.lookup_valid("Hello", None, None, None, LibraryMode::Auto)
                .unwrap()
                .target_text,
            "Привет"
        );
    }

    #[test]
    fn model_change_replaces_equal_rank_entry() {
        let mut temp = TempDb::new("model-change");
        let lib = &mut temp.lib;

        // Write with model-a / v1
        assert_eq!(
            lib.put_global_batch(&[GlobalInput {
                source: "Hello".into(),
                target: "Перевод первый".into(),
                origin: Origin::Model,
                model: Some("model-a".into()),
                prompt_version: Some("v1".into()),
                glossary_hash: None,
            }])
            .unwrap(),
            (1, 0, 0)
        );
        let entry = lib
            .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
            .unwrap();
        assert_eq!(entry.target_text, "Перевод первый");

        // Same source, same rank, but model-b / v2 — should replace
        assert_eq!(
            lib.put_global_batch(&[GlobalInput {
                source: "Hello".into(),
                target: "Перевод второй".into(),
                origin: Origin::Model,
                model: Some("model-b".into()),
                prompt_version: Some("v2".into()),
                glossary_hash: None,
            }])
            .unwrap(),
            (1, 0, 0)
        );
        let entry = lib
            .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
            .unwrap();
        assert_eq!(entry.target_text, "Перевод второй");

        // Same model/prompt again — should NOT replace (no change)
        assert_eq!(
            lib.put_global_batch(&[GlobalInput {
                source: "Hello".into(),
                target: "Перевод второй".into(),
                origin: Origin::Model,
                model: Some("model-b".into()),
                prompt_version: Some("v2".into()),
                glossary_hash: None,
            }])
            .unwrap(),
            (0, 1, 0)
        );
        let entry = lib
            .lookup_valid("Hello", None, None, None, LibraryMode::Auto)
            .unwrap();
        assert_eq!(entry.target_text, "Перевод второй");
    }

    #[test]
    fn mod_entry_model_change_replaces_equal_rank() {
        let mut temp = TempDb::new("mod-model-change");
        let lib = &mut temp.lib;
        let mod_input = |source: &str, target: &str, model: &str, pv: &str| ModInput {
            mod_id: "mod.a".into(),
            mod_name: "Mod A".into(),
            namespace: "ns".into(),
            key: "item.key".into(),
            source: source.into(),
            target: target.into(),
            origin: Origin::Model,
            model: Some(model.into()),
            prompt_version: Some(pv.into()),
            glossary_hash: None,
        };
        lib.put_mod_batch(&[mod_input("Hello", "Первый", "m1", "v1")])
            .unwrap();
        assert_eq!(
            lib.lookup_valid(
                "Hello",
                Some("mod.a"),
                Some("ns"),
                Some("item.key"),
                LibraryMode::Auto
            )
            .unwrap()
            .target_text,
            "Первый"
        );
        lib.put_mod_batch(&[mod_input("Hello", "Второй", "m2", "v2")])
            .unwrap();
        assert_eq!(
            lib.lookup_valid(
                "Hello",
                Some("mod.a"),
                Some("ns"),
                Some("item.key"),
                LibraryMode::Auto
            )
            .unwrap()
            .target_text,
            "Второй"
        );
    }

    #[test]
    fn stats_count_scopes_and_origins() {
        let mut temp = TempDb::new("stats");
        let lib = &mut temp.lib;
        lib.put_global_batch(&[model_entry("Hello", "Привет")])
            .unwrap();
        lib.put_mod_batch(&[ModInput {
            mod_id: "mod.a".into(),
            mod_name: "Mod A".into(),
            namespace: "ns".into(),
            key: "item.key".into(),
            source: "Hello".into(),
            target: "У мода".into(),
            origin: Origin::Mod,
            model: None,
            prompt_version: None,
            glossary_hash: None,
        }])
        .unwrap();

        let stats = lib.stats().unwrap();
        assert_eq!(stats.total, 2);
        assert_eq!(stats.global, 1);
        assert_eq!(stats.mod_entries, 1);
        assert_eq!(stats.by_origin.get("model"), Some(&1));
        assert_eq!(stats.by_origin.get("mod"), Some(&1));
    }
}
