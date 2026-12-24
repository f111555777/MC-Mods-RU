//! Обход папки mods и извлечение локализаций из .jar.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use crate::lang::{LangFormat, parse_json_lang, parse_legacy_lang};
use crate::model::{ModEntry, NamespaceLangs, ScanReport};
use crate::text::needs_translation;

pub struct ScanOptions {
    pub reuse_existing: bool,
    pub skip_non_latin: bool,
    /// Искать и переводить книги Patchouli.
    pub books: bool,
    /// Готовый ресурспак, из которого берутся уже переведённые строки.
    pub pack_path: Option<std::path::PathBuf>,
    /// Кэш переводов: строки, которые уже переведены, не попадают в «к переводу».
    pub cache: Option<crate::translate::Cache>,
    /// Постоянная библиотека переводов.
    pub library: Option<crate::library::Library>,
    pub library_mode: crate::settings::LibraryMode,
}

/// Рекурсивно собирает .jar файлы в папке (без захода в служебные каталоги).
pub fn find_jars(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
        if depth > 6 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if path.is_dir() {
                if name.starts_with('.') || name == "__macosx" || name == ".git" {
                    continue;
                }
                walk(&path, out, depth + 1);
            } else if name.ends_with(".jar") && !name.ends_with("-sources.jar") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out, 0);
    out.sort();
    out
}

pub fn scan(mods_dir: &Path, opts: &mut ScanOptions) -> ScanReport {
    let mut report = ScanReport::default();
    let jars = find_jars(mods_dir);
    if jars.is_empty() {
        report
            .warnings
            .push("В папке не найдено ни одного .jar файла".to_string());
        return report;
    }

    let pack = match opts.pack_path.as_deref() {
        Some(path) => match crate::packsource::load(path) {
            Ok(pack) => pack,
            Err(err) => {
                report
                    .warnings
                    .push(format!("Не удалось прочитать ресурспак: {err:#}"));
                Default::default()
            }
        },
        None => Default::default(),
    };

    for jar in jars {
        match scan_jar(&jar, opts, &pack) {
            Ok(Some(entry)) => report.mods.push(entry),
            Ok(None) => report.jars_without_lang += 1,
            Err(err) => {
                let mut entry = ModEntry::new(jar.clone());
                entry.error = Some(err.to_string());
                report.mods.push(entry);
            }
        }
    }
    report
}

fn scan_jar(
    path: &Path,
    opts: &mut ScanOptions,
    pack: &crate::packsource::PackTranslations,
) -> anyhow::Result<Option<ModEntry>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;

    let names: Vec<String> = archive
        .file_names()
        .flatten()
        .filter(|n| n.starts_with("assets/") && n.contains("/lang/"))
        .map(|n| n.to_string())
        .collect();

    // namespace -> (формат en-файла, путь к ru-файлу)
    let mut en_files: BTreeMap<String, (LangFormat, String)> = BTreeMap::new();
    let mut ru_files: BTreeMap<String, String> = BTreeMap::new();

    for name in &names {
        let parts: Vec<&str> = name.split('/').collect();
        if parts.len() != 4 {
            continue;
        }
        let ns = parts[1].to_string();
        let file_name = parts[3];
        let Some((lang, format)) = crate::lang::lang_file_lang(file_name) else {
            continue;
        };
        if lang == "en_us" {
            // JSON приоритетнее старого .lang.
            let replace = match en_files.get(&ns) {
                Some((existing, _)) => {
                    *existing == LangFormat::Legacy && format == LangFormat::Json
                }
                None => true,
            };
            if replace {
                en_files.insert(ns, (format, name.clone()));
            }
        } else if lang == "ru_ru" {
            ru_files.insert(ns, name.clone());
        }
    }

    let book_counts = if opts.books {
        crate::books::scan(&mut archive)
    } else {
        crate::books::BookCounts::default()
    };

    if en_files.is_empty() && book_counts.pages == 0 {
        return Ok(None);
    }

    let mut entry = ModEntry::new(path.to_path_buf());
    read_metadata(&mut archive, &mut entry);
    entry.book_pages = book_counts.pages;
    entry.book_strings = book_counts.strings;
    entry.book_todo = book_counts.todo;

    for (ns, (format, en_name)) in en_files {
        let Ok(f) = archive.by_name(&en_name) else {
            continue;
        };
        const MAX_LANG_BYTES: u64 = 16 * 1024 * 1024;
        if f.size() > MAX_LANG_BYTES {
            entry.error = Some(format!(
                "{ns}: слишком большой lang-файл (>{MAX_LANG_BYTES} байт)"
            ));
            continue;
        }
        let mut bytes = Vec::new();
        use std::io::Read;
        f.take(MAX_LANG_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_LANG_BYTES {
            entry.error = Some(format!("{ns}: слишком большой lang-файл"));
            continue;
        }
        // Кодировка одного файла не должна валить весь jar: 1.12-моды бывают в cp1251.
        let text = crate::lang::decode_text(&bytes);

        let entries = match format {
            LangFormat::Json => match parse_json_lang(&text) {
                Ok(v) => v,
                Err(err) => {
                    entry.error = Some(format!("Не удалось разобрать namespace {ns}: {err}"));
                    Vec::new()
                }
            },
            LangFormat::Legacy => parse_legacy_lang(&text),
        };
        if entries.is_empty() {
            continue;
        }

        let mut existing = BTreeMap::new();
        let mut mod_existing = BTreeMap::new();
        if opts.reuse_existing {
            if let Some(ru_name) = ru_files.get(&ns) {
                if let Ok(f) = archive.by_name(ru_name) {
                    const MAX_RU_LANG_BYTES: u64 = 16 * 1024 * 1024;
                    let mut ru_bytes = Vec::new();
                    if f.size() <= MAX_RU_LANG_BYTES {
                        let _ = f.take(MAX_RU_LANG_BYTES + 1).read_to_end(&mut ru_bytes);
                    }
                    let ru_text = crate::lang::decode_text(&ru_bytes);
                    let ru_entries = match crate::lang::lang_file_lang(ru_name)
                        .map(|(_, fmt)| fmt)
                        .unwrap_or(LangFormat::Json)
                    {
                        LangFormat::Json => parse_json_lang(&ru_text).unwrap_or_default(),
                        LangFormat::Legacy => parse_legacy_lang(&ru_text),
                    };
                    for (k, v) in ru_entries {
                        if !v.trim().is_empty() {
                            existing.insert(k.clone(), v.clone());
                            mod_existing.insert(k, v);
                        }
                    }
                }
            }
        }

        // Готовый ресурспак перекрывает перевод из мода. Значения, совпадающие
        // с исходником, не считаем переводом — их нужно перевести заново.
        if let Some(pack_ns) = pack.get(&ns) {
            let source: std::collections::HashMap<&str, &str> = entries
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            for (key, value) in pack_ns {
                let unchanged = source
                    .get(key.as_str())
                    .is_some_and(|src| *src == value.as_str());
                if !unchanged {
                    existing.insert(key.clone(), value.clone());
                }
            }
        }

        let ns_strings = entries.len();
        let mut ns_library = 0usize;
        let mut ns_cache = 0usize;
        let mut ns_todo = 0usize;
        for (key, text) in &entries {
            if existing.contains_key(key) || !needs_translation(text, opts.skip_non_latin) {
                continue;
            }
            let library_hit = opts.library.as_mut().and_then(|library| {
                library.lookup_valid(
                    text,
                    Some(entry.mod_id.as_str()),
                    Some(ns.as_str()),
                    Some(key.as_str()),
                    opts.library_mode,
                )
            });
            if library_hit.is_some() {
                ns_library += 1;
            } else if opts
                .cache
                .as_ref()
                .is_some_and(|cache| cache.get_valid(text).is_some())
            {
                ns_cache += 1;
            } else {
                ns_todo += 1;
            }
        }

        entry.strings += ns_strings;
        entry.todo += ns_todo;
        entry.library_strings += ns_library;
        entry.cache_strings += ns_cache;
        entry.namespaces.push(NamespaceLangs {
            namespace: ns,
            entries,
            mod_existing,
            existing,
        });
    }

    if entry.namespaces.is_empty() {
        if entry.book_pages == 0 {
            return Ok(None);
        }
        // Битый lang-файл не должен мешать переводу книг этого мода.
        entry.error = None;
    }
    Ok(Some(entry))
}

fn read_metadata<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    entry: &mut ModEntry,
) {
    // Fabric
    if let Ok(mut f) = archive.by_name("fabric.mod.json") {
        let mut text = String::new();
        let _ =
            std::io::Read::read_to_string(&mut std::io::Read::take(&mut f, 1024 * 1024), &mut text);
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                entry.mod_id = id.to_string();
            }
            if let Some(name) = v.get("name").and_then(|x| x.as_str()) {
                entry.name = name.to_string();
            }
            if let Some(ver) = v.get("version").and_then(|x| x.as_str()) {
                entry.version = ver.to_string();
            }
        }
    }

    // Forge / NeoForge
    for meta in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if !entry.mod_id.is_empty() && !entry.name.is_empty() {
            break;
        }
        if let Ok(mut f) = archive.by_name(meta) {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(
                &mut std::io::Read::take(&mut f, 1024 * 1024),
                &mut text,
            );
            if let Ok(v) = toml::from_str::<toml::Value>(&text) {
                if let Some(mods) = v.get("mods").and_then(|m| m.as_array()) {
                    if let Some(first) = mods.first() {
                        if entry.mod_id.is_empty() {
                            if let Some(id) = first.get("modId").and_then(|x| x.as_str()) {
                                entry.mod_id = id.to_string();
                            }
                        }
                        if entry.name.is_empty() {
                            if let Some(name) = first.get("displayName").and_then(|x| x.as_str()) {
                                entry.name = clean_metadata_name(name);
                            }
                        }
                        if entry.version.is_empty() {
                            if let Some(ver) = first.get("version").and_then(|x| x.as_str()) {
                                if !ver.contains('$') {
                                    entry.version = ver.to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Старый Forge (mcmod.info)
    if entry.mod_id.is_empty() || entry.name.is_empty() {
        if let Ok(mut f) = archive.by_name("mcmod.info") {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(
                &mut std::io::Read::take(&mut f, 1024 * 1024),
                &mut text,
            );
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let first = v.as_array().and_then(|a| a.first()).or_else(|| {
                    v.get("modList")
                        .and_then(|a| a.as_array())
                        .and_then(|a| a.first())
                });
                if let Some(first) = first {
                    if entry.mod_id.is_empty() {
                        if let Some(id) = first.get("modid").and_then(|x| x.as_str()) {
                            entry.mod_id = id.to_string();
                        }
                    }
                    if entry.name.is_empty() {
                        if let Some(name) = first.get("name").and_then(|x| x.as_str()) {
                            entry.name = clean_metadata_name(name);
                        }
                    }
                    if entry.version.is_empty() {
                        if let Some(ver) = first.get("version").and_then(|x| x.as_str()) {
                            entry.version = ver.to_string();
                        }
                    }
                }
            }
        }
    }

    if entry.name.is_empty() {
        entry.name = entry.file_name.trim_end_matches(".jar").to_string();
    }
}

fn clean_metadata_name(name: &str) -> String {
    let cleaned = name
        .replace("${file.jarVersion}", "")
        .replace("§", "")
        .trim()
        .to_string();
    if cleaned.is_empty() {
        String::new()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn toml_document_parses() {
        let text = "modLoader=\"javafml\"\n\n[[mods]]\n\nmodId=\"apotheosis\"\n\nversion=\"7.4.8\"\n\ndisplayName=\"Apotheosis\"\n\n[[dependencies.apotheosis]]\n    modId=\"minecraft\"\n";
        let v: toml::Value = toml::from_str(text).unwrap();
        let id = v
            .get("mods")
            .and_then(|m| m.as_array())
            .and_then(|a| a.first())
            .and_then(|t| t.get("modId"))
            .and_then(|x| x.as_str());
        assert_eq!(id, Some("apotheosis"));
    }

    #[test]
    fn books_only_jar_is_scanned_only_when_books_enabled() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("mcmod-scan-books-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("demo.jar");
        {
            let file = std::fs::File::create(&jar).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(
                "assets/demo/patchouli_books/demo/en_us/categories/x.json",
                options,
            )
            .unwrap();
            zip.write_all(br#"{"name":"Ruby","icon":"minecraft:emerald"}"#)
                .unwrap();
            zip.finish().unwrap();
        }

        let make_opts = |books: bool| crate::scan::ScanOptions {
            reuse_existing: false,
            skip_non_latin: false,
            books,
            pack_path: None,
            cache: None,
            library: None,
            library_mode: crate::settings::LibraryMode::Auto,
        };
        let report = crate::scan::scan(&dir, &mut make_opts(true));
        assert_eq!(report.mods.len(), 1);
        let m = &report.mods[0];
        assert!(m.has_content());
        assert!(!m.has_langs());
        assert_eq!(m.book_pages, 1);
        assert_eq!(m.book_todo, 1);
        assert_eq!(m.book_strings, 1);
        assert_eq!(report.jars_without_lang, 0);

        let report = crate::scan::scan(&dir, &mut make_opts(false));
        assert!(report.mods.is_empty());
        assert_eq!(report.jars_without_lang, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
