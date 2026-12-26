//! Чтение готового ресурспака как источника уже существующих переводов.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};

use crate::lang::{LangFormat, lang_file_lang, parse_json_lang};

/// namespace -> (ключ -> перевод)
pub type PackTranslations = BTreeMap<String, BTreeMap<String, String>>;

/// Страницы книг Patchouli из ресурспака: путь `ru_ru`-страницы -> JSON.
pub type PackBookPages = BTreeMap<String, serde_json::Value>;

const MAX_PACK_PAGE_BYTES: u64 = 8 * 1024 * 1024;

/// Загружает все `assets/<namespace>/lang/ru_ru.json` из zip-пака.
pub fn load(path: &Path) -> Result<PackTranslations> {
    let file =
        File::open(path).with_context(|| format!("не удалось открыть {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("некорректный zip")?;
    let mut out = PackTranslations::new();

    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.to_string();
        let parts: Vec<&str> = name.split('/').collect();
        if parts.len() != 4 || parts[0] != "assets" || parts[2] != "lang" {
            continue;
        }
        let Some((lang, format)) = lang_file_lang(parts[3]) else {
            continue;
        };
        if lang != "ru_ru" {
            continue;
        }
        let mut bytes = Vec::new();
        const MAX_LANG_ENTRY: u64 = 64 * 1024 * 1024;
        if entry.size() > MAX_LANG_ENTRY {
            continue;
        }
        if entry
            .take(MAX_LANG_ENTRY + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        if bytes.len() as u64 > MAX_LANG_ENTRY {
            continue;
        }
        let text = crate::lang::decode_text(&bytes);
        let entries = match format {
            LangFormat::Json => parse_json_lang(&text).ok(),
            LangFormat::Legacy => Some(crate::lang::parse_legacy_lang(&text)),
        };
        let Some(entries) = entries else { continue };
        let slot = out.entry(parts[1].to_string()).or_default();
        for (key, value) in entries {
            if !value.trim().is_empty() {
                slot.insert(key, value);
            }
        }
    }

    Ok(out)
}

fn valid_component(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.contains('\\')
        && !part.contains(':')
        && !part.chars().any(char::is_control)
}

/// Проверяет путь `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>.json`
/// (шаблоны `templates/` не относятся к страницам книги).
fn is_book_page_path(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    if parts.len() < 6
        || parts[0] != "assets"
        || parts[2] != "patchouli_books"
        || parts[4] != "ru_ru"
    {
        return false;
    }
    let rel = &parts[5..];
    if rel[0].eq_ignore_ascii_case("templates") {
        return false;
    }
    if !valid_component(parts[1])
        || !valid_component(parts[3])
        || rel.iter().any(|part| !valid_component(part))
    {
        return false;
    }
    let rel = rel.join("/");
    rel.ends_with(".json") && rel.len() > ".json".len()
}

/// Загружает `ru_ru`-страницы книг Patchouli из zip-пака.
pub fn load_book_pages(path: &Path) -> Result<PackBookPages> {
    let file =
        File::open(path).with_context(|| format!("не удалось открыть {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("некорректный zip")?;
    let mut out = PackBookPages::new();

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = match entry.name() {
            Ok(name) => name.to_string(),
            Err(_) => continue,
        };
        if !is_book_page_path(&name) || entry.size() > MAX_PACK_PAGE_BYTES {
            continue;
        }
        let mut bytes = Vec::new();
        if entry
            .by_ref()
            .take(MAX_PACK_PAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_PACK_PAGE_BYTES
        {
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            out.insert(name, value);
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    #[test]
    fn reads_lang_files_from_pack() {
        let path = std::env::temp_dir().join(format!("mcmod-pack-test-{}.zip", std::process::id()));
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("assets/demo/lang/ru_ru.json", options)
                .unwrap();
            zip.write_all("{\"item.demo\":\"Демо\"}".as_bytes())
                .unwrap();
            zip.finish().unwrap();
        }
        let pack = load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            pack.get("demo")
                .and_then(|m| m.get("item.demo"))
                .map(String::as_str),
            Some("Демо")
        );
    }

    #[test]
    fn reads_book_pages_from_pack_and_skips_templates() {
        let path = std::env::temp_dir().join(format!(
            "mcmod-pack-book-pages-test-{}.zip",
            std::process::id()
        ));
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file(
                "assets/demo/patchouli_books/demo/ru_ru/entries/page.json",
                options,
            )
            .unwrap();
            zip.write_all(r#"{"name":"Рубин"}"#.as_bytes()).unwrap();
            zip.start_file(
                "assets/demo/patchouli_books/demo/ru_ru/templates/tpl.json",
                options,
            )
            .unwrap();
            zip.write_all(r##"{"text":"#text"}"##.as_bytes()).unwrap();
            zip.start_file(
                "assets/demo/patchouli_books/demo/en_us/entries/page.json",
                options,
            )
            .unwrap();
            zip.write_all(r#"{"name":"Ruby"}"#.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let pages = load_book_pages(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(pages.len(), 1);
        assert_eq!(
            pages
                .get("assets/demo/patchouli_books/demo/ru_ru/entries/page.json")
                .and_then(|v| v.get("name"))
                .and_then(|v| v.as_str()),
            Some("Рубин")
        );
    }
}
