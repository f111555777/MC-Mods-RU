//! Определение папки игры и версии Minecraft для `pack_format`.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Context;
use regex::Regex;

/// Варианты `pack_format` для выпадающего списка «Версия игры».
/// Точные номера для версий новее 1.21.8 нужно сверить с официальной документацией/вики Minecraft.
pub const PACK_FORMATS: &[(u32, &str)] = &[
    (3, "1.12.2"),
    (5, "1.16–1.16.1"),
    (6, "1.16.2–1.16.5"),
    (7, "1.17–1.17.1"),
    (8, "1.18–1.18.2"),
    (9, "1.19–1.19.2"),
    (12, "1.19.3"),
    (13, "1.19.4"),
    (15, "1.20–1.20.1"),
    (18, "1.20.2"),
    (22, "1.20.3–1.20.4"),
    (32, "1.20.5–1.20.6"),
    (34, "1.21–1.21.1"),
    (42, "1.21.2–1.21.3"),
    (46, "1.21.4"),
    (55, "1.21.5"),
    (63, "1.21.6"),
    (64, "1.21.7–1.21.8"),
    (65, "1.21.9–1.21.10"),
];

/// Папка игры — сама `mods_dir` или её родитель, если рядом есть её признаки.
pub fn game_dir(mods_dir: &str) -> Option<PathBuf> {
    let dir = Path::new(mods_dir);
    if is_game_dir(dir) {
        return Some(dir.to_path_buf());
    }
    let parent = dir.parent()?;
    if is_game_dir(parent) {
        Some(parent.to_path_buf())
    } else {
        None
    }
}

fn is_game_dir(dir: &Path) -> bool {
    dir.join("options.txt").is_file()
        || dir.join("versions").is_dir()
        || dir.join("resourcepacks").is_dir()
}

pub fn enable_resourcepack(root: &Path, pack_path: &Path) -> anyhow::Result<()> {
    let options = root.join("options.txt");
    let original = fs::read(&options)
        .with_context(|| format!("не удалось прочитать {}", options.display()))?;
    let mut text = String::from_utf8(original.clone())
        .with_context(|| format!("options.txt не является UTF-8: {}", options.display()))?;
    let file_name = pack_path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("имя ресурспака не найдено"))?
        .to_string_lossy();
    let entry = format!("file/{file_name}");

    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut found = false;
    // Не перезаписываем повреждённую строку молча; пользователь сможет восстановить
    // свою резервную копию или исправить options.txt вручную.
    for line in &mut lines {
        if let Some(rest) = line.strip_prefix("resourcePacks:") {
            // Битую строку не переписываем: иначе теряется список паков, который
            // восстановил бы сам пользователь (или игра после его правки).
            let mut entries =
                serde_json::from_str::<Vec<String>>(rest.trim()).with_context(|| {
                    format!(
                        "строка resourcePacks в options.txt повреждена: {} — исправьте вручную",
                        rest.trim()
                    )
                })?;
            if !entries.iter().any(|item| item == &entry) {
                entries.push(entry.clone());
            }
            *line = format!(
                "resourcePacks:{}",
                serde_json::to_string(&entries).unwrap_or_else(|_| "[\"vanilla\"]".to_string())
            );
            found = true;
            break;
        }
    }
    if !found {
        lines.push(format!(
            "resourcePacks:{}",
            serde_json::to_string(&vec!["vanilla".to_string(), entry])
                .unwrap_or_else(|_| "[\"vanilla\"]".to_string())
        ));
    }
    text = lines.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }

    // Резервная копия пишется один раз: повторный запуск не должен затирать оригинал.
    let backup = root.join("options.txt.mcmod-ru.bak");
    if !backup.exists() {
        fs::write(&backup, &original).with_context(|| {
            format!("не удалось сохранить резервную копию {}", backup.display())
        })?;
    }
    // Атомарная запись tmp+rename: обрыв посреди записи не оставит битый options.txt.
    let tmp = root.join("options.txt.mcmod-ru.tmp");
    fs::write(&tmp, &text).with_context(|| format!("не удалось записать {}", tmp.display()))?;
    fs::rename(&tmp, &options)
        .with_context(|| format!("не удалось заменить {}", options.display()))
}

pub fn resourcepacks_dir(mods_dir: &str) -> Option<PathBuf> {
    game_dir(mods_dir).map(|dir| dir.join("resourcepacks"))
}

/// Пытается определить версию Minecraft: лог запуска → `versions/` → профили лаунчера.
pub fn detect_version(game_dir: &Path) -> Option<String> {
    from_latest_log(game_dir)
        .or_else(|| from_versions(game_dir))
        .or_else(|| from_launcher_profiles(game_dir))
}

/// `pack_format` по версии игры. `None` — версия неизвестна таблице.
pub fn pack_format_for(version: &str) -> Option<u32> {
    let parts: Vec<u32> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    if parts.is_empty() {
        return None;
    }
    let major = parts[0];
    // Новая схемы версий Minecraft (26.x и новее): pack_format пока не определён.
    if major == 1 {
        if parts.len() < 2 {
            return None;
        }
        let minor = parts[1];
        let patch = parts.get(2).copied().unwrap_or(0);
        Some(match (minor, patch) {
            (12, _) => 3,
            (16, 0..=1) => 5,
            (16, _) => 6,
            (17, _) => 7,
            (18, _) => 8,
            (19, 0..=2) => 9,
            (19, 3) => 12,
            (19, 4) => 13,
            (20, 0..=1) => 15,
            (20, 2) => 18,
            (20, 3..=4) => 22,
            (20, 5..=6) => 32,
            (21, 0..=1) => 34,
            (21, 2..=3) => 42,
            (21, 4) => 46,
            (21, 5) => 55,
            (21, 6) => 63,
            (21, 7..=8) => 64,
            (21, 9..=10) => 65,
            _ => return None,
        })
    } else {
        // Версии 26.x+: scheme не определён, возвращаем None (нужна сверка с документацией).
        None
    }
}

fn from_latest_log(game_dir: &Path) -> Option<String> {
    let text = read_head_tail(&game_dir.join("logs").join("latest.log"), 256 * 1024)?;
    let re = Regex::new(
        r"(?i)(?:loading minecraft|minecraft version:?|--fml\.mcversion[,\s]+)\s*(\d+\.\d+(?:\.\d+)?)",
    )
    .ok()?;
    re.captures(&text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn from_versions(game_dir: &Path) -> Option<String> {
    let versions = game_dir.join("versions");
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for entry in fs::read_dir(&versions).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        let version = version_from_json(&path, &dir_name).or_else(|| extract_version(&dir_name));
        let Some(version) = version else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        if best.as_ref().map(|(t, _)| modified > *t).unwrap_or(true) {
            best = Some((modified, version));
        }
    }
    best.map(|(_, version)| version)
}

fn version_from_json(dir: &Path, dir_name: &str) -> Option<String> {
    let mut candidates = vec![dir.join(format!("{dir_name}.json"))];
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|e| e == "json").unwrap_or(false) {
                candidates.push(path);
            }
        }
    }
    for path in candidates {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        for key in ["inheritsFrom", "id"] {
            if let Some(value) = json.get(key).and_then(|v| v.as_str()) {
                if let Some(found) = extract_version(value) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn from_launcher_profiles(game_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(game_dir.join("launcher_profiles.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let profiles = json.get("profiles")?.as_object()?;
    let selected = json.get("selectedProfile").and_then(|v| v.as_str());
    let profile = selected.and_then(|name| profiles.get(name)).or_else(|| {
        profiles.values().max_by_key(|p| {
            p.get("lastUsed")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
        })
    })?;
    let version_id = profile.get("lastVersionId").and_then(|v| v.as_str())?;
    extract_version(version_id)
}

fn extract_version(text: &str) -> Option<String> {
    // Сначала ищем классические версии Minecraft (1.x.x), затем новые схемы (26.x и т.п.).
    let re_mc = Regex::new(r"\b1\.\d+(?:\.\d+)?\b").ok()?;
    if let Some(m) = re_mc.find(text) {
        return Some(m.as_str().to_string());
    }
    let re_any = Regex::new(r"\b\d+\.\d+(?:\.\d+)?\b").ok()?;
    re_any.find(text).map(|m| m.as_str().to_string())
}

fn read_head_tail(path: &Path, max: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut buf = Vec::new();
    let head_len = max.min(len);
    let mut head = vec![0u8; head_len as usize];
    file.read_exact(&mut head).ok()?;
    buf.extend_from_slice(&head);
    if len > head_len {
        let tail_start = len.saturating_sub(max).max(head_len);
        file.seek(SeekFrom::Start(tail_start)).ok()?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).ok()?;
        buf.extend_from_slice(&tail);
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_versions() {
        assert_eq!(pack_format_for("1.12.2"), Some(3));
        assert_eq!(pack_format_for("1.16"), Some(5));
        assert_eq!(pack_format_for("1.16.1"), Some(5));
        assert_eq!(pack_format_for("1.16.2"), Some(6));
        assert_eq!(pack_format_for("1.16.5"), Some(6));
        assert_eq!(pack_format_for("1.19.2"), Some(9));
        assert_eq!(pack_format_for("1.19.3"), Some(12));
        assert_eq!(pack_format_for("1.19.4"), Some(13));
        assert_eq!(pack_format_for("1.20.1"), Some(15));
        assert_eq!(pack_format_for("1.20.4"), Some(22));
        assert_eq!(pack_format_for("1.20.6"), Some(32));
        assert_eq!(pack_format_for("1.21.1"), Some(34));
        assert_eq!(pack_format_for("1.21.4"), Some(46));
        assert_eq!(pack_format_for("1.21.8"), Some(64));
    }

    #[test]
    fn table_matches_version_ranges() {
        let cases = [
            ("1.16.1", 5),
            ("1.16.5", 6),
            ("1.17.1", 7),
            ("1.18.2", 8),
            ("1.19.3", 12),
            ("1.19.4", 13),
            ("1.21.3", 42),
            ("1.21.5", 55),
            ("1.21.6", 63),
            ("1.21.7", 64),
        ];
        for (version, format) in cases {
            assert_eq!(pack_format_for(version), Some(format), "{version}");
            assert!(PACK_FORMATS.iter().any(|(value, _)| *value == format));
        }
    }

    #[test]
    fn unknown_versions() {
        assert_eq!(pack_format_for("1.7.10"), None);
        assert_eq!(pack_format_for("2.0"), None);
        assert_eq!(pack_format_for("abc"), None);
    }

    #[test]
    fn enables_resourcepack_in_options() {
        let dir = std::env::temp_dir().join(format!("mcmod-options-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("options.txt"),
            "language:ru_ru\nresourcePacks:[\"vanilla\"]\n",
        )
        .unwrap();
        let pack = dir.join("mody-ru.zip");
        enable_resourcepack(&dir, &pack).unwrap();
        let text = fs::read_to_string(dir.join("options.txt")).unwrap();
        assert!(text.contains("resourcePacks:"));
        assert!(text.contains("file/mody-ru.zip"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn enables_resourcepack_when_line_is_missing_and_is_idempotent() {
        let dir =
            std::env::temp_dir().join(format!("mcmod-options-missing-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("options.txt"), "language:ru_ru\n").unwrap();
        let pack = dir.join("mody-ru.zip");

        enable_resourcepack(&dir, &pack).unwrap();
        enable_resourcepack(&dir, &pack).unwrap();

        let text = fs::read_to_string(dir.join("options.txt")).unwrap();
        assert!(text.contains("resourcePacks:[\"vanilla\",\"file/mody-ru.zip\"]"));
        assert_eq!(text.matches("file/mody-ru.zip").count(), 1);
        assert!(dir.join("options.txt.mcmod-ru.bak").is_file());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_version_from_names() {
        assert_eq!(
            extract_version("1.20.1-forge-47.2.0").as_deref(),
            Some("1.20.1")
        );
        assert_eq!(
            extract_version("fabric-loader-0.16.9-1.21.1").as_deref(),
            Some("1.21.1")
        );
        assert_eq!(extract_version("no numbers here"), None);
    }
}
