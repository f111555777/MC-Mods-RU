//! Работа с текстом: токены подстановок, эвристики «нужно ли переводить».

use std::sync::OnceLock;

use regex::Regex;

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(%(?:\d+\$)?[-+ 0#']*\d*(?:\.\d+)?[a-zA-Z%])",
            r"|(§[0-9a-fk-orA-FK-OR])",
            r"|(\$\{[^}]{0,80}\})",
            r"|(\{\{[^}]{0,80}\}\})",
            r"|(\{[a-z0-9_.]{1,40}\})",
            r"|(&#[0-9a-fA-F]{6})",
            r"|(\\x\{00a7\}[0-9a-fk-orA-FK-OR])",
            // Patchouli-синтаксис форматирования: $(p), $(br2), $(#3DB53D), $(4)...</>()
            r"|(\$\([^)]{0,60}\))",
        ))
        .expect("валидная регулярка токенов")
    })
}

/// Заменяет подстановки/цветовые коды на маркеры `[[0]]`, `[[1]]`, ...
/// Возвращает текст и список исходных токенов.
pub fn protect(text: &str) -> (String, Vec<String>) {
    let mut tokens: Vec<String> = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in token_re().find_iter(text) {
        out.push_str(&text[last..m.start()]);
        // У каждого вхождения свой маркер: иначе потерянный из двух `%s` не заметен.
        tokens.push(m.as_str().to_string());
        out.push_str(&format!("[[{}]]", tokens.len() - 1));
        last = m.end();
    }
    out.push_str(&text[last..]);
    (out, tokens)
}

fn marker_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[\d+\]\]").expect("валидная регулярка маркеров"))
}

/// Возвращает исходный текст, если в переводе сохранились все маркеры.
pub fn restore(text: &str, tokens: &[String]) -> Option<String> {
    let mut out = text.to_string();
    for (i, token) in tokens.iter().enumerate() {
        let marker = format!("[[{i}]]");
        if !out.contains(&marker) {
            return None;
        }
        out = out.replace(&marker, token);
    }
    // Остались маркеры нашего формата, которых не было в исходнике, —
    // модель их выдумала. Текст вроде `[[Следующая запись]]` не трогаем.
    if marker_re().is_match(&out) {
        return None;
    }
    Some(out)
}

pub fn strip_tokens(text: &str) -> String {
    token_re().replace_all(text, " ").to_string()
}

/// Токены перевода должны совпадать с исходником по числу вхождений:
/// потерянный или лишний `%s`/`§a` роняет клиент при подстановке.
pub fn tokens_balanced(source: &str, translated: &str) -> bool {
    let mut all: Vec<&str> = token_re()
        .find_iter(source)
        .chain(token_re().find_iter(translated))
        .map(|m| m.as_str())
        .collect();
    all.sort_unstable();
    all.dedup();
    all.iter()
        .all(|token| source.matches(*token).count() == translated.matches(*token).count())
}

fn has_cyrillic(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}'))
}

fn has_latin_letters(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_alphabetic())
}

fn looks_like_path(text: &str) -> bool {
    let t = text.trim();
    if t.contains("://") || t.starts_with("minecraft:") {
        return true;
    }
    // Однострочные игровые комментарии вида «#text» могут быть реальной меткой,
    // поэтому не считаем все строки с # путём или мусором.
    let no_space = !t.chars().any(char::is_whitespace);
    if no_space && (t.contains('/') || t.contains('\\')) {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    [".png", ".jpg", ".ogg", ".json", ".nbt", ".mcmeta", ".jar"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Нужно ли переводить строку.
pub fn needs_translation(text: &str, skip_non_latin: bool) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if looks_like_path(trimmed) {
        return false;
    }
    let stripped = strip_tokens(trimmed);
    if !has_latin_letters(&stripped) {
        if has_cyrillic(&stripped) {
            return false;
        }
        // Смешанные и нелатинские скрипты не пропускаем без явной латинской буквы.
        return !stripped.is_empty() && !skip_non_latin;
    }
    if skip_non_latin && has_cyrillic(&stripped) && !has_latin_letters(&stripped) {
        return false;
    }
    true
}

/// Грубая оценка «похоже ли на осмысленный текст», чтобы не гонять мусор в модель.
pub fn is_mostly_code(text: &str) -> bool {
    let total = text.chars().count().max(1);
    let meaningful = text
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || ".,:;!?'\"-()/".contains(*c))
        .count();
    meaningful * 100 / total < 55
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_printf_and_colors() {
        let (text, toks) = protect("§aHello %s, you have %1$d apples");
        assert!(text.contains("[[0]]") && text.contains("[[1]]") && text.contains("[[2]]"));
        assert_eq!(toks.len(), 3);
        let restored = restore(&text, &toks).unwrap();
        assert_eq!(restored, "§aHello %s, you have %1$d apples");
    }

    #[test]
    fn rejects_invented_markers_but_keeps_book_brackets() {
        assert!(restore("Клавиша [[0]] и оружие", &[]).is_none());
        let book = "§8[[Следующая запись]]§0\nТекст";
        assert_eq!(restore(book, &[]).as_deref(), Some(book));
    }

    #[test]
    fn keeps_each_repeated_placeholder_distinct() {
        let (text, toks) = protect("Deals %s and %s chance");
        assert_eq!(toks.len(), 2);
        assert!(text.contains("[[0]]") && text.contains("[[1]]"));
        // Модель потеряла второй аргумент — перевод не принимается.
        assert!(restore("Урон [[0]] и шанс", &toks).is_none());
        // Лишний литеральный `%s` тоже не проходит проверку.
        assert!(!tokens_balanced("Deals %s and %s", "Урон %s и %s и %s"));
        assert!(tokens_balanced("Deals %s and %s", "Урон %s и %s"));
    }

    #[test]
    fn protects_patchouli_syntax() {
        for src in [
            "$(4)Deadly$() и $(p)",
            "$(p)",
            "$(br2)",
            "$(#3DB53D)",
            "$(l:apotheosis:adventure/affix_loot)",
            "$(кванты)",
            "$(item.tipped)",
        ] {
            let (guarded, toks) = protect(src);
            assert!(!toks.is_empty(), "не защищён: {src}");
            let restored = restore(&guarded, &toks).unwrap();
            assert_eq!(restored, src, "roundtrip сломан: {src}");
            assert!(tokens_balanced(src, &restored));
        }
    }

    #[test]
    fn detects_translation_need() {
        assert!(needs_translation("Diamond Pickaxe", true));
        assert!(!needs_translation("Алмазная кирка", true));
        assert!(!needs_translation("   ", true));
        assert!(!needs_translation("textures/gui/button.png", true));
        assert!(!needs_translation("%s", true));
        assert!(needs_translation("A", true));
        assert!(needs_translation("#Level", true));
        assert!(needs_translation("Русский / Latin", false));
        assert!(!needs_translation("Русский текст", true));
    }
}
