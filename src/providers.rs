//! Провайдеры перевода: локальный llama.cpp (llama-server) и любой OpenAI-совместимый API.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::settings::{ProviderKind, Settings, openai_url_error};
use crate::text::strip_tokens;

const SYSTEM_PROMPT: &str = r#"Ты — профессиональный переводчик интерфейсов Minecraft-модов на русский язык.

Правила:
1. Переводи естественным русским языком, в стиле официальной локализации Minecraft.
2. Названия предметов, блоков и механик — с заглавной буквы, без точки в конце.
3. Описания и подсказки — обычными предложениями, допустима точка в конце.
4. НЕ переводи: ники, названия модов и брендов (Mekanism, Create, AE2, Applied Energistics), имена собственные, единицы измерения (FE, RF, mB, kJ), технические сокращения и идентификаторы.
5. Токены вида [[0]], [[1]], [[2]] — это подстановки (%s, %d) и служебные последовательности. Сохраняй их без изменений, ровно в тех же местах.
6. Сохраняй переводы строк (\n) и ведущие/хвостовые пробелы.
7. Не добавляй пояснений, комментариев и markdown.
8. Если строка уже на русском или состоит из одного названия бренда — верни её без изменений.
9. Для кнопок мыши пиши «ПКМ» и «ЛКМ», клавиши — «Shift», «Ctrl», «Alt». Не используй «щёлкните»/«щёлните»."#;

pub struct Translator {
    agent: ureq::Agent,
    kind: ProviderKind,
    base: String,
    model: String,
    key: String,
    temperature: f32,
    pub system_prompt: String,
}

/// Ошибка HTTP-ответа с кодом: нужна, чтобы отличить 429/5xx (повторяем)
/// от 4xx вроде 401 (повторять бессмысленно).
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        // Один запрос не должен висеть 15 минут: отмена проверяется только между батчами.
        .timeout_global(Some(Duration::from_secs(300)))
        .http_status_as_error(false)
        .build();
    ureq::Agent::new_with_config(config)
}

fn trim_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

/// Прячет ключ в тексте ошибки, если провайдер вернул его в теле ответа.
fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

/// llama.cpp: адрес можно указывать и корнем сервера, и с `/v1` на конце.
fn llama_base(url: &str) -> String {
    let url = trim_url(url);
    if let Some(base) = url.strip_suffix("/v1") {
        return base.to_string();
    }
    url
}

impl Translator {
    pub fn new(settings: &Settings) -> Self {
        let base = match settings.provider {
            ProviderKind::Llama => llama_base(settings.base_url()),
            ProviderKind::OpenAi => trim_url(settings.base_url()),
        };
        Self {
            agent: agent(),
            kind: settings.provider,
            base,
            model: settings.model().to_string(),
            key: settings.api_key().to_string(),
            temperature: settings.temperature,
            system_prompt: SYSTEM_PROMPT.to_string(),
        }
    }

    pub fn describe(&self) -> String {
        format!("{} · {}", self.kind.label(), self.model)
    }

    fn post_json(&self, path: &str, body: Value) -> Result<Value> {
        if self.base.is_empty() {
            bail!("не задан адрес API в настройках");
        }
        if self.model.is_empty() {
            bail!("не задана модель в настройках");
        }
        if self.kind == ProviderKind::OpenAi {
            // Повторная проверка перед каждым запросом: конфиг могли поправить
            // вручную или он остался от старой версии, ключ не должен уйти по HTTP.
            if let Some(err) = openai_url_error(&self.base) {
                bail!("{err}");
            }
        }
        let url = format!("{}{}", self.base, path);
        let mut request = self
            .agent
            .post(url.as_str())
            .header("Content-Type", "application/json");
        if !self.key.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.key));
        }
        let response = request
            .send_json(&body)
            .with_context(|| format!("POST {url}"))?;

        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let mut response = response;
        let body = response.body_mut();
        let text = body
            .read_to_string()
            .with_context(|| format!("чтение ответа {url}"))?;
        if text.len() > 10 * 1024 * 1024 {
            anyhow::bail!(
                "ответ слишком большой ({}) — превышает лимит 10 МБ",
                text.len()
            );
        }

        if !(200..300).contains(&status) {
            let brief = redact_secret(&text.chars().take(400).collect::<String>(), &self.key);
            return Err(ApiError {
                status,
                retry_after,
                message: format!("{url} вернул HTTP {status}: {brief}"),
            }
            .into());
        }
        serde_json::from_str::<Value>(&text).with_context(|| {
            format!(
                "ответ не JSON: {}",
                redact_secret(&text.chars().take(200).collect::<String>(), &self.key)
            )
        })
    }

    /// Отправляет системный + пользовательский промпт, возвращает сырой текст ответа.
    ///
    /// `schema` — JSON-схема ответа. llama.cpp применяет её как грамматику
    /// (structured output): модель физически не может пропустить ключи, поэтому
    /// строки не теряются. Остальные провайдеры получают обычный JSON-объект.
    pub fn complete(&self, user: &str, schema: Option<&Value>) -> Result<String> {
        let body = match self.kind {
            ProviderKind::Llama => {
                let mut body = json!({
                    "model": self.model,
                    "messages": [
                        {"role": "system", "content": self.system_prompt},
                        {"role": "user", "content": user}
                    ],
                    "temperature": self.temperature,
                    "stream": false,
                    // У «думающих» моделей (Qwen и др.) рассуждения съедают
                    // больше токенов, чем сам перевод.
                    "chat_template_kwargs": {"enable_thinking": false}
                });
                if let Some(schema) = schema {
                    body["response_format"] = json!({
                        "type": "json_schema",
                        "json_schema": {"name": "translations", "strict": true, "schema": schema}
                    });
                }
                body
            }
            ProviderKind::OpenAi => json!({
                "model": self.model,
                "messages": [
                    {"role": "system", "content": self.system_prompt},
                    {"role": "user", "content": user}
                ],
                "temperature": self.temperature,
                "stream": false
            }),
        };

        let path = match self.kind {
            ProviderKind::Llama => "/v1/chat/completions",
            ProviderKind::OpenAi => "/chat/completions",
        };
        let value = self.post_json(path, body)?;

        value
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| anyhow!("в ответе {path} нет текста перевода"))
    }
}

/// Проверка соединения + список доступных моделей (если сервер их отдаёт).
pub fn list_models(settings: &Settings) -> Result<Vec<String>> {
    let agent = agent();
    let base = match settings.provider {
        ProviderKind::Llama => llama_base(settings.base_url()),
        ProviderKind::OpenAi => trim_url(settings.base_url()),
    };
    if base.is_empty() {
        bail!("не задан адрес API");
    }
    if let Some(err) = settings.openai_https_required() {
        bail!("{err}");
    }

    match settings.provider {
        ProviderKind::Llama => {
            let url = format!("{base}/v1/models");
            let response = agent
                .get(url.as_str())
                .call()
                .with_context(|| format!("GET {url}"))?;
            let mut response = response;
            let status = response.status().as_u16();
            let body = response.body_mut();
            let text = body.read_to_string()?;
            if text.len() > 10 * 1024 * 1024 {
                anyhow::bail!(
                    "ответ слишком большой ({}) — превышает лимит 10 МБ",
                    text.len()
                );
            }
            if !(200..300).contains(&status) {
                bail!(
                    "{url} вернул HTTP {status}: {}",
                    text.chars().take(300).collect::<String>()
                );
            }
            let value: Value = serde_json::from_str(&text).context("ответ llama-server не JSON")?;
            let models = value
                .get("data")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m.get("id").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Ok(models)
        }
        ProviderKind::OpenAi => {
            let url = format!("{base}/models");
            let mut request = agent.get(url.as_str());
            if !settings.api_key().is_empty() {
                request = request.header("Authorization", format!("Bearer {}", settings.api_key()));
            }
            let response = request.call().with_context(|| format!("GET {url}"))?;
            let mut response = response;
            let status = response.status().as_u16();
            let body = response.body_mut();
            let text = body.read_to_string()?;
            if text.len() > 10 * 1024 * 1024 {
                anyhow::bail!(
                    "ответ слишком большой ({}) — превышает лимит 10 МБ",
                    text.len()
                );
            }
            if !(200..300).contains(&status) {
                // Иначе 401 «неверный ключ» выглядел бы как «соединение есть, моделей нет».
                let brief = redact_secret(
                    &text.chars().take(300).collect::<String>(),
                    settings.api_key(),
                );
                bail!("{url} вернул HTTP {status}: {brief}");
            }
            let value: Value = serde_json::from_str(&text).context("ответ сервера не JSON")?;
            let models = value
                .get("data")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m.get("id").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Ok(models)
        }
    }
}

fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(map) => map
            .get("translation")
            .or_else(|| map.get("text"))
            .and_then(as_text),
        _ => None,
    }
}

fn fill(value: &Value, out: &mut [Option<String>], sources: &[String]) {
    match value {
        Value::Array(items) => {
            if items.len() == out.len() {
                for (i, item) in items.iter().enumerate() {
                    out[i] = as_text(item);
                }
            }
        }
        Value::Object(map) => {
            let numeric: Vec<usize> = map
                .keys()
                .filter_map(|k| k.trim().parse::<usize>().ok())
                .collect();
            // Полный набор ключей 1..=N — типичная 1-based нумерация модели.
            let one_based = !out.is_empty()
                && numeric.len() == out.len()
                && !numeric.contains(&0)
                && numeric.iter().all(|i| *i <= out.len());
            if !one_based && numeric.iter().any(|i| *i >= out.len()) {
                // Сдвигать нельзя: чужие переводы уйдут не в те ключи. Ответ отбрасываем.
                return;
            }
            let mut matched = 0usize;
            for (key, val) in map {
                let Some(text) = as_text(val) else { continue };
                if let Ok(mut index) = key.trim().parse::<usize>() {
                    if one_based {
                        index -= 1;
                    }
                    if index < out.len() {
                        out[index] = Some(text);
                        matched += 1;
                    }
                } else if let Some(index) = sources.iter().position(|s| s == key) {
                    out[index] = Some(text);
                    matched += 1;
                }
            }
            if matched == 0 {
                // Модель обернула результат: {"translations": {...}}
                for val in map.values() {
                    if val.is_object() || val.is_array() {
                        fill(val, out, sources);
                        if out.iter().any(Option::is_some) {
                            break;
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn find_json(raw: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(raw.trim()) {
        return Some(value);
    }
    let start = raw.find(['{', '['])?;
    let end = raw.rfind(['}', ']'])?;
    if end > start {
        return serde_json::from_str::<Value>(&raw[start..=end]).ok();
    }
    None
}

/// Пост-проверка качества перевода.
/// Перевод на русский должен содержать кириллицу: латинский ответ — это либо
/// непереведённая строка, либо отказ/рассуждение модели. Исключение — исходник
/// без латиницы (уже русский или из символов), для него обратный перевод не судим.
pub fn validate_translation(source: &str, translated: &str) -> bool {
    let out = strip_tokens(translated);
    // Вывод из одних маркеров [[n]] без текста — не перевод.
    let visible: String = out
        .chars()
        .filter(|c| !matches!(c, '[' | ']') && !c.is_ascii_digit())
        .collect();
    if visible.trim().is_empty() {
        return false;
    }
    if out.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) {
        return true;
    }
    // Бренды/аббревиатуры (AE2, RF и т.п.) могут сохраняться как есть.
    // Смотрим на исходник без цветовых кодов и токенов: иначе «&7Sword»
    // или «Find 3 apples» считались бы брендом из-за цифры в коде/числе
    // и непереведённая строка принималась бы за перевод.
    let src = strip_tokens(source);
    let src_visible = src.trim();
    let source_is_brand = src_visible.chars().any(|c| c.is_ascii_alphabetic())
        && src_visible
            .chars()
            .all(|c| c.is_ascii_uppercase() || !c.is_alphabetic());
    if source_is_brand && src_visible == out.trim() {
        return true;
    }
    !src_visible.chars().any(|c| c.is_ascii_alphabetic())
}

/// Полная проверка перевода для кэша и библиотеки: токены, артефакты старой
/// обработки `%`, отсутствие обрывов и признаки перевода (кириллица).
pub fn translation_valid(source: &str, translated: &str) -> bool {
    crate::text::tokens_balanced(source, translated)
        && !crate::text::has_token_artifacts(translated)
        && validate_translation(source, translated)
        && !crate::text::looks_truncated(source, translated)
}

/// Разбирает ответ модели в массив переводов по позициям.
/// `sources` — исходные строки (на случай, если модель вернула объект «строка: перевод»).
/// Только разобранный JSON: свободный текст — это не перевод, а отказ или рассуждение.
pub fn parse_translations(raw: &str, sources: &[String]) -> Vec<Option<String>> {
    let mut out = vec![None; sources.len()];
    if let Some(value) = find_json(raw) {
        fill(&value, &mut out, sources);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        llama_base, parse_translations, redact_secret, translation_valid, validate_translation,
    };

    #[test]
    fn llama_base_accepts_root_and_v1() {
        assert_eq!(llama_base("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(
            llama_base("http://127.0.0.1:8080/v1/"),
            "http://127.0.0.1:8080"
        );
    }

    #[test]
    fn error_text_redacts_api_key() {
        assert_eq!(
            redact_secret("invalid key sk-secret-123", "sk-secret-123"),
            "invalid key [redacted]"
        );
        assert_eq!(redact_secret("no key here", ""), "no key here");
    }

    #[test]
    fn english_source_with_english_output_is_rejected() {
        assert!(!validate_translation(
            "Click to open the recipe book",
            "Click to open the recipe book"
        ));
    }

    #[test]
    fn english_source_with_russian_output_is_accepted() {
        assert!(validate_translation(
            "Click to open the recipe book",
            "Нажмите, чтобы открыть книгу рецептов"
        ));
    }

    #[test]
    fn russian_source_is_never_rejected() {
        // Даже если модель вернула латынь, для русскоязычного оригинала не считаем это ошибкой.
        assert!(validate_translation("Алмазный слиток", "Diamond Ingot"));
    }

    #[test]
    fn digits_and_color_codes_do_not_turn_english_into_a_brand() {
        assert!(!validate_translation("Find 3 apples", "Find 3 apples"));
        assert!(!validate_translation(
            "Hello &6traveler&r,",
            "Hello &6traveler&r,"
        ));
        // Бренд/аббревиатура без изменений — можно.
        assert!(validate_translation("AE2", "AE2"));
        assert!(validate_translation("&7RF&r", "&7RF&r"));
        // А вот строка с цветом и словами — уже нет.
        assert!(!validate_translation(
            "&7Diamond Sword&r",
            "&7Diamond Sword&r"
        ));
    }

    #[test]
    fn marker_only_output_is_rejected() {
        // Модель вернула только маркер [[0]] без текста — не принимается.
        assert!(!validate_translation("Click here to open", "[[0]]"));
    }

    #[test]
    fn tokens_do_not_block_validation() {
        assert!(validate_translation(
            "You have %s items",
            "У вас %s предметов"
        ));
    }

    #[test]
    fn english_answer_without_cyrillic_is_rejected() {
        // Отказ модели и непереведённая строка выглядят одинаково — не принимаем.
        assert!(!validate_translation(
            "Right-click to activate",
            "I'm sorry, but I cannot help with that request."
        ));
        assert!(!validate_translation("Ruby", "Ruby"));
    }

    #[test]
    fn translation_valid_rejects_truncation_and_artifacts() {
        assert!(translation_valid(
            "§7Charging Time (2:00)",
            "§7Время зарядки (2:00)"
        ));
        assert!(translation_valid(
            "25% chance of an extra portion",
            "25% шанс дополнительной порции"
        ));
        assert!(!translation_valid(
            "Increase esoteric edge damage by 5 percent.",
            "Увеличьте урон от "
        ));
        assert!(!translation_valid(
            "Sheep have a 50% chance to instantly regrow their wool.",
            "Овцы имеют 50% c% шанс мгновенно отрастить свою шерсть."
        ));
    }

    #[test]
    fn one_based_keys_are_normalized() {
        let sources = vec!["Right-click to activate".to_string(), "Ruby".to_string()];
        let out = parse_translations(r#"{"1":"ПКМ","2":"Рубин"}"#, &sources);
        assert_eq!(
            out,
            vec![Some("ПКМ".to_string()), Some("Рубин".to_string())]
        );
    }

    #[test]
    fn keys_out_of_range_are_dropped_instead_of_shifted() {
        let sources: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let out = parse_translations(r#"{"1":"Раз","2":"Два","4":"Четыре"}"#, &sources);
        assert!(out.iter().all(Option::is_none));
    }

    #[test]
    fn plain_text_response_is_not_a_translation() {
        let sources = vec!["Right-click to activate".to_string()];
        assert_eq!(parse_translations("ПКМ", &sources), vec![None]);
    }
}
