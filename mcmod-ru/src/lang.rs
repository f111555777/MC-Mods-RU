//! Разбор и сборка файлов локализации Minecraft.
//!
//! Современные версии (1.13+) используют `assets/<namespace>/lang/ru_ru.json`,
//! старые (1.12-) — `ru_ru.lang` со строками `key=value`.

use anyhow::{Context, Result};
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LangFormat {
    Json,
    Legacy,
}

/// Парсит JSON-локализацию. Вложенные объекты разворачиваются в точечные ключи.
pub fn parse_json_lang(text: &str) -> Result<Vec<(String, String)>> {
    // BOM допускается: некоторые моды (например, Large Meals) кладут BOM в JSON.
    let text = text.trim_start_matches('\u{feff}');
    let value: Value = serde_json::from_str(text).context("некорректный JSON")?;
    let mut out = Vec::new();
    flatten(&value, "", &mut out);
    Ok(out)
}

fn flatten(value: &Value, prefix: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(v, &key, out);
            }
        }
        Value::String(s) => out.push((prefix.to_string(), s.clone())),
        Value::Null => {}
        Value::Bool(_) | Value::Number(_) => out.push((prefix.to_string(), value.to_string())),
        Value::Array(_) => {}
    }
}

/// Парсит старый формат `.lang` (`key=value`, `#` — комментарий).
pub fn parse_legacy_lang(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value
            .replace("\\n", "\n")
            .replace("\\r", "\r");
        out.push((key.to_string(), value));
    }
    out
}

/// Сериализует записи в JSON-локализацию (как её ожидает Minecraft).
pub fn to_json_lang(entries: &[(String, String)]) -> String {
    let mut map = Map::new();
    for (k, v) in entries {
        map.insert(k.clone(), Value::String(v.clone()));
    }
    let mut text =
        serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    text
}

/// Декодирует байты файла локализации. 1.12-моды часто кладут cp1251:
/// такой файл важнее прочитать, чем уронить весь jar.
pub fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes
            .iter()
            .map(|b| match b {
                0xC0..=0xFF => char::from_u32(0x410 + (*b as u32 - 0xC0)).unwrap_or('\u{FFFD}'),
                0xA8 => 'Ё',
                0xB8 => 'ё',
                _ => *b as char,
            })
            .collect(),
    }
}

/// Сериализует записи в старый `.lang` (Minecraft 1.12 и ниже).
pub fn to_legacy_lang(entries: &[(String, String)]) -> String {
    let mut text = String::new();
    for (key, value) in entries {
        text.push_str(&key.replace('\n', "\\n").replace('\r', "\\r"));
        text.push('=');
        text.push_str(&value.replace('\n', "\\n").replace('\r', "\\r"));
        text.push('\n');
    }
    text
}

/// Имя файла локализации внутри пака для нужного формата.
pub fn lang_path(namespace: &str, format: LangFormat) -> String {
    match format {
        LangFormat::Json => format!("assets/{namespace}/lang/ru_ru.json"),
        // В 1.12 код языка в имени файла — `ru_RU`, регистр важен.
        LangFormat::Legacy => format!("assets/{namespace}/lang/ru_RU.lang"),
    }
}

/// Определяет язык по имени файла: `en_us.json`, `en_us.lang`, `en_US.JSON`.
pub fn lang_file_lang(name: &str) -> Option<(String, LangFormat)> {
    let lower = name.to_ascii_lowercase();
    let (lang, rest) = lower.rsplit_once('.')?;
    let format = match rest {
        "json" => LangFormat::Json,
        "lang" => LangFormat::Legacy,
        _ => return None,
    };
    Some((lang.to_string(), format))
}

#[cfg(test)]
mod tests {
    use super::{
        LangFormat, decode_text, lang_path, parse_json_lang, parse_legacy_lang, to_json_lang,
        to_legacy_lang,
    };

    #[test]
    fn json_lang_with_bom_parses() {
        let text = "\u{feff}{\"item.a\":\"Hi\"}";
        let v = parse_json_lang(text).unwrap();
        assert_eq!(v, vec![("item.a".to_string(), "Hi".to_string())]);
    }

    #[test]
    fn legacy_lang_ignores_comments_and_empty_keys() {
        let text = "# comment\r\nitem.one=Hello\r\n=ignored\r\n// comment\r\nitem.two=World";
        assert_eq!(
            parse_legacy_lang(text),
            vec![
                ("item.one".to_string(), "Hello".to_string()),
                ("item.two".to_string(), "World".to_string()),
            ]
        );
    }

    #[test]
    fn json_serialization_contains_entries() {
        let entries = [("item.one".to_string(), "Привет".to_string())];
        let text = to_json_lang(&entries);
        assert!(text.contains("item.one"));
        assert!(text.contains("Привет"));
    }

    #[test]
    fn cp1251_lang_is_decoded_not_dropped() {
        let bytes = b"item.one=\xcb\xe5\xe3\xe5\xed\xe4\xe0\xf0\xed\xfb\xe9 \xec\xe5\xf7";
        let text = decode_text(bytes);
        assert_eq!(text, "item.one=Легендарный меч");
    }

    #[test]
    fn legacy_round_trip_and_paths() {
        let entries = [("item.one".to_string(), "Легендарный меч".to_string())];
        let text = to_legacy_lang(&entries);
        assert_eq!(parse_legacy_lang(&text), entries);
        assert_eq!(
            lang_path("demo", LangFormat::Legacy),
            "assets/demo/lang/ru_RU.lang"
        );
        assert_eq!(
            lang_path("demo", LangFormat::Json),
            "assets/demo/lang/ru_ru.json"
        );
    }
}
