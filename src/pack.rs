//! Сборка ресурспака с русскими локализациями.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::lang::{
    LangFormat, lang_file_lang, lang_path, parse_json_lang, parse_legacy_lang, to_json_lang,
    to_legacy_lang,
};

pub struct PackSpec<'a> {
    pub name: &'a str,
    pub pack_format: u32,
    pub description: &'a str,
    /// namespace -> (ключ -> перевод)
    pub namespaces: &'a BTreeMap<String, BTreeMap<String, String>>,
}

pub fn write_resource_pack(out_dir: &Path, spec: &PackSpec<'_>) -> Result<PathBuf> {
    if spec.namespaces.values().all(BTreeMap::is_empty) {
        anyhow::bail!("нечего записывать: нет ни одного перевода");
    }
    write_pack_archive(
        out_dir,
        spec.name,
        spec.pack_format,
        spec.description,
        Some(spec.namespaces),
    )
}

/// Создаёт ресурспак только с `pack.mcmeta` — заготовку под книги Patchouli,
/// когда языковых строк для пака нет.
pub fn write_pack_skeleton(
    out_dir: &Path,
    name: &str,
    pack_format: u32,
    description: &str,
) -> Result<PathBuf> {
    write_pack_archive(out_dir, name, pack_format, description, None)
}

fn write_pack_archive(
    out_dir: &Path,
    name: &str,
    pack_format: u32,
    description: &str,
    namespaces: Option<&BTreeMap<String, BTreeMap<String, String>>>,
) -> Result<PathBuf> {
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("не удалось создать папку {}", out_dir.display()))?;

    let file_stem = sanitize_file_name(name);
    let path = out_dir.join(format!("{file_stem}.zip"));
    // Пишем в tmp и подменяем после успешной записи: обрыв не должен убить старый пак.
    let tmp = path.with_extension("zip.tmp");
    let file =
        File::create(&tmp).with_context(|| format!("не удалось создать {}", tmp.display()))?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);

    let meta = format!(
        "{{\n  \"pack\": {{\n    \"pack_format\": {},\n    \"description\": {}\n  }}\n}}\n",
        pack_format,
        serde_json::to_string(description).unwrap_or_else(|_| "\"Русификация модов\"".into())
    );
    zip.start_file("pack.mcmeta", options)?;
    zip.write_all(meta.as_bytes())?;

    if let Some(namespaces) = namespaces {
        for (namespace, entries) in namespaces {
            if entries.is_empty() {
                continue;
            }
            let list: Vec<(String, String)> = entries
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let name = lang_path(namespace, format_for(pack_format));
            zip.start_file(name, options)?;
            zip.write_all(render(format_for(pack_format), &list).as_bytes())?;
        }
    }

    zip.finish().map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err
    })?;
    if path.exists() {
        let backup = path.with_extension("zip.bak");
        let _ = std::fs::remove_file(&backup);
        std::fs::rename(&path, &backup)
            .with_context(|| format!("не удалось сохранить копию {}", path.display()))?;
    }
    std::fs::rename(&tmp, &path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::anyhow!(
            "не удалось записать {} — закройте игру и повторите: {err}",
            path.display()
        )
    })?;
    Ok(path)
}

/// 1.13+ (`pack_format` 4) читает JSON-локализации, 1.12 и ниже — только `ru_RU.lang`.
pub fn format_for(pack_format: u32) -> LangFormat {
    if pack_format < 4 {
        LangFormat::Legacy
    } else {
        LangFormat::Json
    }
}

fn render(format: LangFormat, list: &[(String, String)]) -> String {
    match format {
        LangFormat::Json => to_json_lang(list),
        LangFormat::Legacy => to_legacy_lang(list),
    }
}

fn parse_lang(text: &str, format: LangFormat) -> Result<Vec<(String, String)>> {
    match format {
        LangFormat::Json => parse_json_lang(text),
        LangFormat::Legacy => Ok(parse_legacy_lang(text)),
    }
}

/// Дописывает переводы в уже готовый ресурспак, не создавая новый файл.
///
/// Остальные файлы пака (pack.mcmeta, текстуры и т.п.) сохраняются как есть.
/// Для namespace, которые есть в `namespaces`, содержимое русской локализации
/// сливается: старые ключи остаются, новые/изменённые перезаписываются.
/// Формат берётся из самого пака, а `format` — для новых файлов.
pub fn update_resource_pack(
    path: &Path,
    namespaces: &BTreeMap<String, BTreeMap<String, String>>,
    format: LangFormat,
) -> Result<PathBuf> {
    merge_resource_pack(path, path, namespaces, format, true)
}

/// Создаёт новый zip `target` на основе содержимого `source` (все файлы
/// копируются как есть) и вливает в него переводы `namespaces`.
/// Исходный `source` при `target != source` не изменяется.
pub fn write_resource_pack_from(
    source: &Path,
    target: &Path,
    namespaces: &BTreeMap<String, BTreeMap<String, String>>,
    format: LangFormat,
) -> Result<PathBuf> {
    merge_resource_pack(source, target, namespaces, format, true)
}

/// Копирует ресурспак в новый файл (атомарно, с резервной копией при замене).
pub fn copy_resource_pack(source: &Path, target: &Path) -> Result<PathBuf> {
    let empty: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    merge_resource_pack(source, target, &empty, LangFormat::Json, false)
}

fn merge_resource_pack(
    source_path: &Path,
    target_path: &Path,
    namespaces: &BTreeMap<String, BTreeMap<String, String>>,
    format: LangFormat,
    require_changes: bool,
) -> Result<PathBuf> {
    if source_path == target_path && !require_changes {
        return Ok(target_path.to_path_buf());
    }
    let source = File::open(source_path)
        .with_context(|| format!("не удалось открыть {}", source_path.display()))?;
    let mut archive = zip::ZipArchive::new(source).context("некорректный zip")?;

    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("не удалось создать папку {}", parent.display()))?;
    }
    let tmp = target_path.with_extension("zip.tmp");
    let file =
        File::create(&tmp).with_context(|| format!("не удалось создать {}", tmp.display()))?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);

    let mut touched = 0usize;
    let mut written: HashSet<String> = HashSet::new();

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.to_string();
        if name.ends_with('/') {
            continue;
        }

        if let Some((ns, pack_format)) = lang_namespace(&name) {
            if let Some(values) = namespaces.get(ns.as_str()) {
                const MAX_LANG_ENTRY: u64 = 64 * 1024 * 1024;
                if entry.size() > MAX_LANG_ENTRY {
                    anyhow::bail!("слишком большая lang-запись: {name}");
                }
                let mut bytes = Vec::with_capacity(entry.size().min(MAX_LANG_ENTRY) as usize);
                entry
                    .take(MAX_LANG_ENTRY + 1)
                    .read_to_end(&mut bytes)
                    .with_context(|| format!("не удалось прочитать {name}"))?;
                if bytes.len() as u64 > MAX_LANG_ENTRY {
                    anyhow::bail!("слишком большая lang-запись: {name}");
                }
                let mut merged: BTreeMap<String, String> =
                    parse_lang(&crate::lang::decode_text(&bytes), pack_format)
                        .with_context(|| format!("не удалось разобрать {name}"))?
                        .into_iter()
                        .filter(|(_, v)| !v.trim().is_empty())
                        .collect();
                for (key, value) in values {
                    merged.insert(key.clone(), value.clone());
                }
                let list: Vec<(String, String)> = merged.into_iter().collect();
                let target = lang_path(&ns, pack_format);
                // Дедупликация: если целевой путь уже записан, пропускаем.
                if written.contains(&target) {
                    continue;
                }
                zip.start_file(target.clone(), options)?;
                zip.write_all(render(pack_format, &list).as_bytes())?;
                written.insert(target);
                touched += 1;
                continue;
            }
        }

        if !written.insert(name.clone()) {
            continue;
        }
        const MAX_PACK_ENTRY: u64 = 512 * 1024 * 1024;
        if entry.size() > MAX_PACK_ENTRY {
            anyhow::bail!("слишком большая запись в ресурспаке: {name}");
        }
        zip.start_file(name.clone(), options)?;
        // Потоковое копирование не держит текстуры и другие файлы целиком в RAM.
        // Сырьё копируется как есть, а не декодируется.
        std::io::copy(&mut entry, &mut zip)
            .with_context(|| format!("не удалось скопировать запись {name}"))?;
    }

    for (ns, values) in namespaces {
        let target = lang_path(ns, format);
        if written.contains(&target) || values.is_empty() {
            continue;
        }
        let list: Vec<(String, String)> =
            values.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        zip.start_file(target.clone(), options)?;
        zip.write_all(render(format, &list).as_bytes())?;
        written.insert(target);
        touched += 1;
    }

    zip.finish().map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err
    })?;
    if require_changes && touched == 0 {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("нечего записывать: нет ни одного перевода");
    }
    // Резервная копия оригинала перед заменой (не затираем существующий .bak).
    let backup = target_path.with_extension("zip.bak");
    if !backup.exists() && target_path.exists() {
        let _ = std::fs::copy(target_path, &backup);
    }
    std::fs::rename(&tmp, target_path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::anyhow!(
            "не удалось заменить {} — закройте игру и повторите: {err}",
            target_path.display()
        )
    })?;
    Ok(target_path.to_path_buf())
}

/// Добавляет/заменяет файлы в существующем ресурспаке (например, страницы книг
/// Patchouli), сохраняя остальные записи и `pack.mcmeta` как есть.
/// Копирует zip через tmp + rename, `.bak` создаёт только если его ещё нет.
pub fn append_entries(path: &Path, files: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    if files.is_empty() {
        return Ok(path.to_path_buf());
    }
    let source =
        File::open(path).with_context(|| format!("не удалось открыть {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(source).context("некорректный zip")?;

    let tmp = path.with_extension("zip.tmp");
    let file =
        File::create(&tmp).with_context(|| format!("не удалось создать {}", tmp.display()))?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);

    let mut provided: BTreeMap<&str, &[u8]> = BTreeMap::new();
    for (name, bytes) in files {
        provided.insert(name.as_str(), bytes.as_slice());
    }
    let mut written: HashSet<String> = HashSet::new();

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.to_string();
        if name.ends_with('/') {
            continue;
        }
        if let Some(bytes) = provided.get(name.as_str()) {
            if written.insert(name.clone()) {
                zip.start_file(name, options)?;
                zip.write_all(bytes)?;
            }
            continue;
        }
        if !written.insert(name.clone()) {
            continue;
        }
        const MAX_PACK_ENTRY: u64 = 512 * 1024 * 1024;
        if entry.size() > MAX_PACK_ENTRY {
            anyhow::bail!("слишком большая запись в ресурспаке: {name}");
        }
        zip.start_file(name.clone(), options)?;
        std::io::copy(&mut entry, &mut zip)
            .with_context(|| format!("не удалось скопировать запись {name}"))?;
    }

    for (name, bytes) in files {
        if written.insert(name.clone()) {
            zip.start_file(name.clone(), options)?;
            zip.write_all(bytes)?;
        }
    }

    zip.finish().map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err
    })?;
    let backup = path.with_extension("zip.bak");
    if !backup.exists() && path.exists() {
        let _ = std::fs::copy(path, &backup);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::anyhow!(
            "не удалось заменить {} — закройте игру и повторите: {err}",
            path.display()
        )
    })?;
    Ok(path.to_path_buf())
}

/// Возвращает namespace и формат, если путь — русская локализация в паке.
fn lang_namespace(name: &str) -> Option<(String, LangFormat)> {
    let parts: Vec<&str> = name.split('/').collect();
    if parts.len() != 4 || parts[0] != "assets" || parts[2] != "lang" {
        return None;
    }
    match lang_file_lang(parts[3]) {
        Some((lang, format)) if lang == "ru_ru" => Some((parts[1].to_string(), format)),
        _ => None,
    }
}

/// Имя файла пака (`<имя>.zip`) без недопустимых символов.
pub fn pack_file_name(name: &str) -> String {
    sanitize_file_name(name)
}

fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ' | '(' | ')' | '+' | ',') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    let stem = if cleaned.is_empty() {
        "mody-ru".to_string()
    } else {
        cleaned
    };
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.split('.').next().unwrap_or_default(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        );
    let stem = if reserved { format!("_{stem}") } else { stem };
    stem.chars()
        .take(200)
        .collect::<String>()
        .trim_end_matches('.')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn sanitizes_windows_pack_names() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name(""), "mody-ru");
        assert!(sanitize_file_name(&"a".repeat(300)).chars().count() <= 200);
    }

    #[test]
    fn writes_pack_atomically_and_keeps_previous_version() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut namespaces = BTreeMap::new();
        let mut values = BTreeMap::new();
        values.insert("item.a".to_string(), "Первый".to_string());
        namespaces.insert("demo".to_string(), values);
        let spec = PackSpec {
            name: "Atomic",
            pack_format: 15,
            description: "тест",
            namespaces: &namespaces,
        };

        let path = write_resource_pack(&dir, &spec).unwrap();
        assert!(path.exists());
        assert!(!dir.join("Atomic.zip.tmp").exists());
        write_resource_pack(&dir, &spec).unwrap();
        // Предыдущая версия не пропала, мусорного tmp не осталось.
        let backup = dir.join("Atomic.zip.bak");
        assert!(backup.exists());
        assert!(!dir.join("Atomic.zip.tmp").exists());
        assert!(std::fs::read(&backup).is_ok_and(|data| !data.is_empty()));
    }

    #[test]
    fn empty_pack_is_not_written() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let namespaces: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let spec = PackSpec {
            name: "Empty",
            pack_format: 15,
            description: "тест",
            namespaces: &namespaces,
        };
        assert!(write_resource_pack(&dir, &spec).is_err());
        assert!(!dir.join("Empty.zip").exists());
    }

    #[test]
    fn updates_existing_pack_in_place() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.zip");
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("pack.mcmeta", options).unwrap();
            zip.write_all(b"{\"pack\":{\"pack_format\":15}}").unwrap();
            zip.start_file("assets/demo/lang/ru_ru.json", options)
                .unwrap();
            zip.write_all("{\"item.a\":\"Старое\",\"item.keep\":\"Оставить\"}".as_bytes())
                .unwrap();
            zip.start_file("assets/demo/extra.txt", options).unwrap();
            zip.write_all(b"sentinel").unwrap();
        }

        let mut namespaces = BTreeMap::new();
        let mut values = BTreeMap::new();
        values.insert("item.a".to_string(), "Новое".to_string());
        values.insert("item.b".to_string(), "Добавлено".to_string());
        namespaces.insert("demo".to_string(), values);

        update_resource_pack(&path, &namespaces, LangFormat::Json).unwrap();

        let file = File::open(&path).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut meta = String::new();
        zip.by_name("pack.mcmeta")
            .unwrap()
            .read_to_string(&mut meta)
            .unwrap();
        assert!(meta.contains("pack_format"));

        let mut lang = String::new();
        zip.by_name("assets/demo/lang/ru_ru.json")
            .unwrap()
            .read_to_string(&mut lang)
            .unwrap();
        let parsed: BTreeMap<String, String> =
            parse_json_lang(&lang).unwrap().into_iter().collect();
        assert_eq!(parsed.get("item.a").map(String::as_str), Some("Новое"));
        assert_eq!(
            parsed.get("item.keep").map(String::as_str),
            Some("Оставить")
        );
        assert_eq!(parsed.get("item.b").map(String::as_str), Some("Добавлено"));

        let mut extra = String::new();
        zip.by_name("assets/demo/extra.txt")
            .unwrap()
            .read_to_string(&mut extra)
            .unwrap();
        assert_eq!(extra, "sentinel");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_resource_pack_from_seeds_new_zip_without_touching_source() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-from-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("old.zip");
        {
            let file = File::create(&source).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("pack.mcmeta", options).unwrap();
            zip.write_all(b"{\"pack\":{\"pack_format\":15}}").unwrap();
            zip.start_file("assets/demo/lang/ru_ru.json", options)
                .unwrap();
            zip.write_all(r#"{"item.a":"Старое","item.keep":"Оставить"}"#.as_bytes())
                .unwrap();
            zip.start_file("assets/demo/textures/custom.bin", options)
                .unwrap();
            zip.write_all(&[0u8, 1, 2, 255]).unwrap();
            zip.finish().unwrap();
        }
        let source_bytes = std::fs::read(&source).unwrap();
        let target = dir.join("new name.zip");
        let namespaces = BTreeMap::from([(
            "demo".to_string(),
            BTreeMap::from([
                ("item.a".to_string(), "Новое".to_string()),
                ("item.b".to_string(), "Добавлено".to_string()),
            ]),
        )]);
        let path =
            write_resource_pack_from(&source, &target, &namespaces, LangFormat::Json).unwrap();
        assert_eq!(path, target);
        assert_eq!(
            std::fs::read(&source).unwrap(),
            source_bytes,
            "исходный пак не должен меняться"
        );
        assert!(!dir.join("new name.zip.tmp").exists());

        let mut zip = zip::ZipArchive::new(File::open(&target).unwrap()).unwrap();
        let mut lang = String::new();
        zip.by_name("assets/demo/lang/ru_ru.json")
            .unwrap()
            .read_to_string(&mut lang)
            .unwrap();
        let parsed: BTreeMap<String, String> =
            parse_json_lang(&lang).unwrap().into_iter().collect();
        assert_eq!(parsed.get("item.a").map(String::as_str), Some("Новое"));
        assert_eq!(
            parsed.get("item.keep").map(String::as_str),
            Some("Оставить")
        );
        assert_eq!(parsed.get("item.b").map(String::as_str), Some("Добавлено"));
        let mut meta = String::new();
        zip.by_name("pack.mcmeta")
            .unwrap()
            .read_to_string(&mut meta)
            .unwrap();
        assert!(meta.contains("pack_format"));
        let mut custom = Vec::new();
        zip.by_name("assets/demo/textures/custom.bin")
            .unwrap()
            .read_to_end(&mut custom)
            .unwrap();
        assert_eq!(custom, vec![0, 1, 2, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_resource_pack_copies_entries_and_allows_same_path() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.zip");
        {
            let file = File::create(&source).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("pack.mcmeta", options).unwrap();
            zip.write_all(b"{\"pack\":{\"pack_format\":15}}").unwrap();
            zip.finish().unwrap();
        }
        let copy = dir.join("copy.zip");
        assert_eq!(copy_resource_pack(&source, &copy).unwrap(), copy);
        let mut zip = zip::ZipArchive::new(File::open(&copy).unwrap()).unwrap();
        let mut meta = String::new();
        zip.by_name("pack.mcmeta")
            .unwrap()
            .read_to_string(&mut meta)
            .unwrap();
        assert_eq!(meta, "{\"pack\":{\"pack_format\":15}}");
        // Совпадение путей — не ошибка и не перезапись.
        assert_eq!(copy_resource_pack(&source, &source).unwrap(), source);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn updates_pack_and_preserves_binary_and_custom_entries() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-preserve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.zip");
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("assets/demo/lang/ru_ru.json", options)
                .unwrap();
            zip.write_all(r#"{"item.a":"Старый"}"#.as_bytes()).unwrap();
            zip.start_file("assets/demo/textures/custom.bin", options)
                .unwrap();
            zip.write_all(&[0u8, 1, 2, 255]).unwrap();
            zip.finish().unwrap();
        }

        let namespaces = BTreeMap::from([(
            "demo".to_string(),
            BTreeMap::from([("item.a".to_string(), "Новый".to_string())]),
        )]);
        update_resource_pack(&path, &namespaces, LangFormat::Json).unwrap();

        let mut zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let mut custom = Vec::new();
        zip.by_name("assets/demo/textures/custom.bin")
            .unwrap()
            .read_to_end(&mut custom)
            .unwrap();
        assert_eq!(custom, vec![0, 1, 2, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_existing_lang_does_not_replace_pack() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-invalid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.zip");
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("assets/demo/lang/ru_ru.json", options)
                .unwrap();
            zip.write_all(br#"{"item.a":"#).unwrap();
            zip.finish().unwrap();
        }

        let namespaces = BTreeMap::from([(
            "demo".to_string(),
            BTreeMap::from([("item.b".to_string(), "Добавлено".to_string())]),
        )]);
        assert!(update_resource_pack(&path, &namespaces, LangFormat::Json).is_err());

        let file = File::open(&path).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut lang = String::new();
        zip.by_name("assets/demo/lang/ru_ru.json")
            .unwrap()
            .read_to_string(&mut lang)
            .unwrap();
        assert_eq!(lang, r#"{"item.a":"#);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_pack_format_writes_ru_ru_lang() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let namespaces = BTreeMap::from([(
            "demo".to_string(),
            BTreeMap::from([("item.a".to_string(), "Меч".to_string())]),
        )]);
        let spec = PackSpec {
            name: "Legacy",
            pack_format: 3,
            description: "тест",
            namespaces: &namespaces,
        };
        let path = write_resource_pack(&dir, &spec).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert!(zip.by_name("assets/demo/lang/ru_ru.json").is_err());
        let mut lang = String::new();
        zip.by_name("assets/demo/lang/ru_RU.lang")
            .unwrap()
            .read_to_string(&mut lang)
            .unwrap();
        assert_eq!(lang, "item.a=Меч\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_entries_preserves_replaces_and_adds() {
        let dir = std::env::temp_dir().join(format!("mcmod-pack-append-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.zip");
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("pack.mcmeta", options).unwrap();
            zip.write_all(b"{\"pack\":{\"pack_format\":15}}").unwrap();
            zip.start_file("assets/demo/lang/ru_ru.json", options)
                .unwrap();
            zip.write_all(r#"{"item.a":"Меч"}"#.as_bytes()).unwrap();
            zip.start_file(
                "assets/demo/patchouli_books/demo/ru_ru/categories/old.json",
                options,
            )
            .unwrap();
            zip.write_all(br#"{"name":"Old"}"#).unwrap();
            zip.finish().unwrap();
        }

        let files = vec![
            (
                "assets/demo/patchouli_books/demo/ru_ru/categories/old.json".to_string(),
                r#"{"name":"Новое"}"#.as_bytes().to_vec(),
            ),
            (
                "assets/demo/patchouli_books/demo/ru_ru/categories/new.json".to_string(),
                r#"{"name":"Добавлено"}"#.as_bytes().to_vec(),
            ),
        ];
        append_entries(&path, &files).unwrap();
        assert!(!dir.join("pack.zip.tmp").exists());
        let backup = dir.join("pack.zip.bak");
        assert!(backup.exists());

        let mut zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let mut meta = String::new();
        zip.by_name("pack.mcmeta")
            .unwrap()
            .read_to_string(&mut meta)
            .unwrap();
        assert!(meta.contains("pack_format"));
        let mut lang = String::new();
        zip.by_name("assets/demo/lang/ru_ru.json")
            .unwrap()
            .read_to_string(&mut lang)
            .unwrap();
        assert_eq!(lang, r#"{"item.a":"Меч"}"#);
        let mut old = String::new();
        zip.by_name("assets/demo/patchouli_books/demo/ru_ru/categories/old.json")
            .unwrap()
            .read_to_string(&mut old)
            .unwrap();
        assert_eq!(old, r#"{"name":"Новое"}"#);
        let mut new = String::new();
        zip.by_name("assets/demo/patchouli_books/demo/ru_ru/categories/new.json")
            .unwrap()
            .read_to_string(&mut new)
            .unwrap();
        assert_eq!(new, r#"{"name":"Добавлено"}"#);

        // В .bak остался оригинал до первой правки.
        let mut original = zip::ZipArchive::new(File::open(&backup).unwrap()).unwrap();
        let mut old_backup = String::new();
        original
            .by_name("assets/demo/patchouli_books/demo/ru_ru/categories/old.json")
            .unwrap()
            .read_to_string(&mut old_backup)
            .unwrap();
        assert_eq!(old_backup, r#"{"name":"Old"}"#);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
