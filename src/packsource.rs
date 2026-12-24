//! Чтение готового ресурспака как источника уже существующих переводов.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result};

use crate::lang::{LangFormat, lang_file_lang, parse_json_lang};

/// namespace -> (ключ -> перевод)
pub type PackTranslations = BTreeMap<String, BTreeMap<String, String>>;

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
        use std::io::Read;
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
}
