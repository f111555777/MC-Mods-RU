use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    /// Старые конфиги писали "Ollama" — читаем их как llama.cpp.
    #[serde(alias = "Ollama")]
    Llama,
    OpenAi,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Llama => "llama.cpp (локально)",
            ProviderKind::OpenAi => "Облако (OpenAI-совместимый)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryMode {
    Auto,
    Reviewed,
}

impl Default for LibraryMode {
    fn default() -> Self {
        LibraryMode::Auto
    }
}

impl LibraryMode {
    pub fn label(self) -> &'static str {
        match self {
            LibraryMode::Auto => "Авто (все валидные)",
            LibraryMode::Reviewed => "Только проверенные/mod/pack",
        }
    }
}

// Debug намеренно не реализуется: в структуре хранится openai_key,
// а случайный вывод настроек в лог не должен раскрывать ключ.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub instance_root: String,
    pub mods_dir: String,
    pub out_dir: String,
    pub provider: ProviderKind,

    #[serde(alias = "ollama_url")]
    pub llama_url: String,
    #[serde(alias = "ollama_model")]
    pub llama_model: String,

    pub openai_url: String,
    pub openai_model: String,
    pub openai_key: String,

    pub temperature: f32,
    /// Сколько строк отправлять в одном запросе.
    pub batch_size: usize,
    /// Переводить заново строки, для которых уже есть перевод в моде.
    pub reuse_existing: bool,
    /// Учитывать переводы из готового ресурспака (zip).
    pub existing_pack: bool,
    /// Путь к готовому ресурспаку.
    pub existing_pack_path: String,
    /// Пропускать строки, в которых нет латиницы (уже переведённые).
    pub skip_non_latin: bool,
    /// Использовать постоянную библиотеку переводов.
    pub library_enabled: bool,
    /// Путь к library.db; пустая строка — путь по умолчанию.
    pub library_path: String,
    /// Auto — все валидные записи, Reviewed — только mod/pack/manual/retain.
    pub library_mode: LibraryMode,
    /// Засевать библиотеку из ru_ru модов и выбранного пакета.
    pub library_harvest: bool,
    /// Одноразово перенести старый translations.json (по текущим model/prompt).
    pub library_migrate_legacy: bool,

    /// Переводить книги Patchouli (en_us → ru_ru в тот же ресурспак).
    #[serde(default = "default_true")]
    pub books: bool,
    /// Переводить квесты FTB Quests из `config/ftbquests/quests`.
    #[serde(default = "default_true")]
    pub quests: bool,

    pub pack_name: String,
    /// Подставлять имя пака по выбранным модам (иначе берётся pack_name как есть).
    pub auto_pack_name: bool,
    /// Путь к ресурспаку, записанному прошлым запуском. Удаляется при смене имени
    /// или папки вывода, чтобы старые zip с прошлыми названиями не накапливались.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_pack_path: Option<PathBuf>,
    pub pack_format: u32,
    /// Автоопределение pack_format по версии игры (отключается при ручном выборе).
    pub auto_format: bool,
    /// Сразу включить ресурспак: дописать его в options.txt игры.
    pub enable_resourcepack: bool,
    /// Тёмная тема интерфейса.
    pub dark_theme: bool,
    /// Только для отладки из CLI: ограничить число строк.
    pub max_strings: Option<usize>,
    /// Только для CLI: показать план без перевода и записи файлов.
    pub dry_run: bool,
    /// Папка для сохранения прогресса перевода.
    #[serde(default = "default_progress_dir")]
    pub progress_dir: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

fn default_progress_dir() -> Option<PathBuf> {
    Some(config_dir().join("progress"))
}

impl Default for Settings {
    fn default() -> Self {
        let mods_dir = default_minecraft_mods_dir();
        let out_dir = default_out_dir();
        Self {
            instance_root: String::new(),
            mods_dir: mods_dir.to_string_lossy().to_string(),
            out_dir: out_dir.to_string_lossy().to_string(),
            provider: ProviderKind::Llama,
            llama_url: "http://127.0.0.1:8080".into(),
            llama_model: "qwen3.5-9b".into(),
            openai_url: "https://api.deepseek.com/v1".into(),
            openai_model: "deepseek-chat".into(),
            openai_key: String::new(),
            temperature: 0.2,
            batch_size: 20,
            reuse_existing: true,
            existing_pack: false,
            existing_pack_path: String::new(),
            skip_non_latin: true,
            library_enabled: true,
            library_path: String::new(),
            library_mode: LibraryMode::Auto,
            library_harvest: true,
            library_migrate_legacy: true,
            books: true,
            quests: true,
            pack_name: "mody-ru (RU)".into(),
            auto_pack_name: true,
            last_pack_path: None,
            pack_format: 15,
            auto_format: true,
            enable_resourcepack: false,
            dark_theme: true,
            max_strings: None,
            dry_run: false,
            progress_dir: default_progress_dir(),
        }
    }
}

impl Settings {
    pub fn base_url(&self) -> &str {
        match self.provider {
            ProviderKind::Llama => self.llama_url.trim(),
            ProviderKind::OpenAi => self.openai_url.trim(),
        }
    }

    pub fn model(&self) -> &str {
        match self.provider {
            ProviderKind::Llama => self.llama_model.trim(),
            ProviderKind::OpenAi => self.openai_model.trim(),
        }
    }

    pub fn api_key(&self) -> &str {
        match self.provider {
            ProviderKind::Llama => "",
            ProviderKind::OpenAi => self.openai_key.trim(),
        }
    }

    /// Подставляет папку mods из корня сборки. Папку вывода не меняем:
    /// пользователь сам выбирает, куда класть ресурспак.
    pub fn apply_instance_root(&mut self) -> anyhow::Result<()> {
        let root = self.instance_root.trim();
        if root.is_empty() {
            return Ok(());
        }
        let root = PathBuf::from(root);
        let mods = root.join("mods");
        if !mods.is_dir() {
            anyhow::bail!("папка mods не найдена в корне сборки: {}", root.display());
        }
        self.mods_dir = mods.to_string_lossy().to_string();
        Ok(())
    }

    pub fn pack_path(&self) -> Option<PathBuf> {
        if !self.existing_pack {
            return None;
        }
        let raw = self.existing_pack_path.trim();
        if raw.is_empty() {
            return None;
        }
        Some(PathBuf::from(raw))
    }

    /// Папка квестов FTB Quests в корне сборки. Если `instance_root` задан,
    /// смотрим только в него; иначе — рядом с папкой `mods` (её родитель).
    pub fn quests_dir(&self) -> Option<PathBuf> {
        let root = self.instance_root.trim();
        if !root.is_empty() {
            let dir = std::path::Path::new(root)
                .join("config")
                .join("ftbquests")
                .join("quests");
            return dir.is_dir().then_some(dir);
        }
        let mods = self.mods_dir.trim();
        if mods.is_empty() {
            return None;
        }
        let mods = std::path::Path::new(mods);
        let dir = mods
            .parent()?
            .join("config")
            .join("ftbquests")
            .join("quests");
        dir.is_dir().then_some(dir)
    }

    /// OpenAI требует HTTPS — иначе ключ уйдёт по открытому HTTP.
    /// Локальные адреса (127.0.0.1/localhost) допускаются для своего сервера.
    pub fn openai_https_required(&self) -> Option<String> {
        if self.provider == ProviderKind::OpenAi {
            openai_url_error(&self.openai_url)
        } else {
            None
        }
    }

    pub fn config_path() -> PathBuf {
        crate::settings::config_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        match parse_config(&bytes) {
            Ok(settings) => settings,
            Err(err) => {
                let bad = path.with_extension("json.bad");
                let _ = std::fs::copy(&path, &bad);
                let warning = format!(
                    "Конфиг не разобран ({err}); копия сохранена в {}, работаю на настройках по умолчанию",
                    bad.display()
                );
                eprintln!("{warning}");
                let _ = LOAD_WARNING.set(warning);
                Self::default()
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        use anyhow::Context;

        if let Some(err) = self.openai_https_required() {
            return Err(anyhow::anyhow!(err));
        }

        let path = Self::config_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("не удалось создать папку {}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).context("не удалось сериализовать config")?;
        // tmp+rename: обрыв посреди записи не оставит битый конфиг.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &text)
            .with_context(|| format!("не удалось записать {}", tmp.display()))?;
        if path.exists() {
            let backup = path.with_extension("json.bak");
            std::fs::copy(&path, &backup).with_context(|| {
                format!("не удалось сохранить резервную копию {}", backup.display())
            })?;
        }
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("не удалось заменить {}", path.display()))
    }
}

/// Проверяет, что authority HTTP-URL указывает ровно на локальный хост
/// (`127.0.0.1`, `localhost` или `[::1]`) и не содержит лишних символов
/// после хоста/порта. `localhost.evil.example` и `localhost@evil.example`
/// локальными не считаются.
fn is_local_http_authority(authority: &str) -> bool {
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let (host, rest) = if let Some(after_open) = host_port.strip_prefix('[') {
        match after_open.split_once(']') {
            Some((host, rest)) => (host, rest),
            None => return false,
        }
    } else {
        match host_port.find(':') {
            Some(idx) => (&host_port[..idx], &host_port[idx..]),
            None => (host_port, ""),
        }
    };
    let port_ok = rest.is_empty()
        || (rest.starts_with(':')
            && rest.len() > 1
            && rest[1..].chars().all(|ch| ch.is_ascii_digit()));
    port_ok
        && matches!(
            host.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
}

/// Проверяет URL OpenAI-провайдера: только `https://`, кроме локальных
/// `http://127.0.0.1`, `http://localhost` и `http://[::1]` (свой сервер).
/// Возвращает текст ошибки, если URL небезопасен.
pub fn openai_url_error(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return None;
    }
    if lower.starts_with("http://") {
        let authority = url[7..].split(['/', '?', '#']).next().unwrap_or("");
        if is_local_http_authority(authority) {
            return None;
        }
        return Some(format!(
            "OpenAI-провайдер требует URL со схемой https (найдено http): {url}"
        ));
    }
    Some(format!(
        "OpenAI-провайдер поддерживает только https:// (или локальный http://127.0.0.1 / http://localhost / http://[::1]): {url}"
    ))
}

static LOAD_WARNING: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Ошибка чтения конфига при последнем `load()` — показать пользователю.
pub fn load_warning() -> Option<&'static str> {
    LOAD_WARNING.get().map(String::as_str)
}

/// Блокнот и PowerShell пишут BOM: serde_json на нём падает, и настройки
/// молча терялись бы. BOM снимаем перед разбором.
fn parse_config(bytes: &[u8]) -> Result<Settings, serde_json::Error> {
    serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes))
}

pub fn config_dir() -> PathBuf {
    // Позволяет запускать отдельный экземпляр со своими настройками и кэшем
    // (например, для проверки на копии данных, не трогая рабочие).
    if let Some(home) = std::env::var_os("MCMOD_RU_HOME") {
        let path = PathBuf::from(home);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mcmod-ru")
}

pub fn data_dir() -> PathBuf {
    config_dir().join("cache")
}

pub fn default_out_dir() -> PathBuf {
    dirs::document_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mcmod-ru")
}

fn default_minecraft_mods_dir() -> PathBuf {
    if let Some(data) = dirs::data_dir() {
        let game = data.join(".minecraft");
        if game.is_dir() {
            return game.join("mods");
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("mods")
}

#[cfg(test)]
mod tests {
    use super::{ProviderKind, openai_url_error, parse_config};

    #[test]
    fn config_with_bom_is_parsed() {
        let json = r#"{"provider":"OpenAi","openai_model":"model-from-config"}"#;
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(json.as_bytes());
        let parsed = parse_config(&bytes).expect("BOM не должен ломать разбор");
        assert_eq!(parsed.model(), "model-from-config");
    }

    #[test]
    fn broken_config_is_an_error_not_defaults() {
        assert!(parse_config(b"{\"provider\":").is_err());
    }

    #[test]
    fn legacy_ollama_config_is_read_as_llama() {
        let json = r#"{"provider":"Ollama","ollama_url":"http://127.0.0.1:8080","ollama_model":"translator:latest"}"#;
        let parsed = parse_config(json.as_bytes()).expect("старый конфиг должен читаться");
        assert_eq!(parsed.provider, ProviderKind::Llama);
        assert_eq!(parsed.base_url(), "http://127.0.0.1:8080");
        assert_eq!(parsed.model(), "translator:latest");
    }

    #[test]
    fn removed_fields_in_old_config_are_ignored() {
        let json = r#"{"glossary_path":"glossary.txt","install_to_game":true,"pack_format":34}"#;
        let parsed = parse_config(json.as_bytes()).expect("старые поля не должны ломать конфиг");
        assert_eq!(parsed.pack_format, 34);
        assert!(parsed.books, "книги Patchouli включены по умолчанию");
        assert!(parsed.quests, "квесты FTB Quests включены по умолчанию");
    }

    #[test]
    fn books_flag_is_read_from_config() {
        let parsed = parse_config(br#"{"books":false}"#).expect("конфиг должен читаться");
        assert!(!parsed.books);
    }

    #[test]
    fn quests_flag_is_read_from_config() {
        let parsed = parse_config(br#"{"quests":false}"#).expect("конфиг должен читаться");
        assert!(!parsed.quests);
    }

    #[test]
    fn openai_url_requires_https_except_local_hosts() {
        assert_eq!(openai_url_error("https://api.example.com/v1"), None);
        assert_eq!(openai_url_error("http://127.0.0.1:11434/v1"), None);
        assert_eq!(openai_url_error("http://localhost:8080/v1"), None);
        assert_eq!(openai_url_error("http://LOCALHOST/v1"), None);
        assert_eq!(openai_url_error("http://[::1]:8080/v1"), None);
        assert_eq!(openai_url_error("http://[::1]/v1"), None);
        for unsafe_url in [
            "http://example.com/v1",
            "HTTP://api.example.com/v1",
            "ftp://api.example.com/v1",
            "http://localhost.evil.example/v1",
            "http://127.0.0.1.evil.example/v1",
            "http://localhost@evil.example/v1",
            "http://[::1].evil.example/v1",
            "http://localhost:8080@evil.example/v1",
            "http://localhost:abc/v1",
            "http://::1/v1",
        ] {
            assert!(
                openai_url_error(unsafe_url).is_some(),
                "должен быть отклонён: {unsafe_url}"
            );
        }
    }
}
