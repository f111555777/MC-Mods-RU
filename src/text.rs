//! Работа с текстом: токены подстановок, цветовые коды, эвристики «нужно ли переводить».

use std::sync::OnceLock;

use regex::Regex;

/// Жёсткие токены: их потеря или искажение ломает подстановку в игре.
/// Цветовые коды `§x` сюда не входят — модель часто их теряет, поэтому
/// форматирование переносится из исходника отдельно (`restore_formatting`).
fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            // Кастомные плейсхолдеры вида %COST%, %TAKEN_DAMAGE% — проверяем раньше printf.
            r"(%[A-Z][A-Z0-9_]*%)",
            // printf/Java format. В флагах намеренно нет пробела: иначе «25% chance»
            // принималось бы за спецификатор «% c», а «50% damage» — за «% d».
            // Набор спецификаторов без редких c/C/t/T/n/b/h, чтобы не ловить «%COST%».
            r"|(%(?:\d+\$)?[-+#0',(]*\d*(?:\.\d+)?[sSdoxXeEfgGaA%])",
            r"|(\$\{[^}]{0,80}\})",
            r"|(\{\{[^}]{0,80}\}\})",
            r"|(\{[a-z0-9_.]{1,40}\})",
            // Любые фигурные вставки в одной строке: `{image:...}`, `{@pagebreak}`,
            // lang-ключи квестов `{atm9.quest...}`. Их содержимое не переводится.
            r"|(\{[^{}\r\n]{1,300}\})",
            r"|(&#[0-9a-fA-F]{6})",
            // Цветовые/стилевые коды FTB Quests (`&7`, `&l`, `&r`): переносим
            // как жёсткие токены, чтобы модель не теряла форматирование.
            r"|(&[0-9a-fk-or])",
            r"|(\\x\{00a7\}[0-9a-fk-orA-FK-OR])",
            // Patchouli-синтаксис форматирования: $(p), $(br2), $(#3DB53D), $(4)...
            r"|(\$\([^)]{0,60}\))",
            // Литеральные `\n` в строках квестов (FTB сам превращает их в переносы).
            r"|(\\n)",
        ))
        .expect("валидная регулярка токенов")
    })
}

fn color_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"§[0-9a-fk-orA-FK-OR]").expect("валидная регулярка цветов"))
}

fn color_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:§[0-9a-fk-orA-FK-OR])+").expect("валидная регулярка префикса цветов")
    })
}

fn color_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:§[0-9a-fk-orA-FK-OR])+$").expect("валидная регулярка суффикса цветов")
    })
}

/// Заменяет подстановки на маркеры `[[0]]`, `[[1]]`, ... и убирает цветовые коды `§x`
/// (их вернёт `restore_formatting` после перевода).
/// Возвращает текст и список исходных жёстких токенов.
pub fn protect(text: &str) -> (String, Vec<String>) {
    let plain = color_re().replace_all(text, "");
    let mut tokens: Vec<String> = Vec::new();
    let mut out = String::with_capacity(plain.len());
    let mut last = 0;
    for m in token_re().find_iter(&plain) {
        out.push_str(&plain[last..m.start()]);
        // У каждого вхождения свой маркер: иначе потерянный из двух `%s` не заметен.
        tokens.push(m.as_str().to_string());
        out.push_str(&format!("[[{}]]", tokens.len() - 1));
        last = m.end();
    }
    out.push_str(&plain[last..]);
    (out, tokens)
}

fn marker_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[\d+\]\]").expect("валидная регулярка маркеров"))
}

fn marker_with_space_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[ \t]*\[\[\d+\]\][ \t]*").expect("валидная регулярка маркеров с пробелами")
    })
}

fn remove_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in marker_with_space_re().find_iter(text) {
        out.push_str(&text[last..m.start()]);
        let matched = m.as_str();
        let lead = matched.starts_with(' ') || matched.starts_with('\t');
        let trail = matched.ends_with(' ') || matched.ends_with('\t');
        if lead && trail {
            // Маркер стоял между словами: оставляем один пробел.
            out.push(' ');
        } else if !lead && !trail {
            let before = text[..m.start()].chars().next_back();
            let after = text[m.end()..].chars().next();
            if before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric)
            {
                out.push(' ');
            }
        }
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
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
    if marker_re().is_match(&out) {
        // Если в исходнике токенов не было, модель могла выдумать маркер
        // (например, [[0]] в обычном предложении) — просто убираем его.
        // Если токены были, лишний маркер означает сбитую нумерацию — бракуем.
        if tokens.is_empty() {
            return Some(remove_markers(&out));
        }
        return None;
    }
    Some(out)
}

/// Переносит цветовые коды из исходника в перевод: ведущие коды каждой строки
/// и хвостовой сброс (`§r`). Внутренние коды не восстанавливаются.
/// Идемпотентна: если модель сама сохранила код, дублировать его не будет.
pub fn restore_formatting(source: &str, translated: &str) -> String {
    if !color_re().is_match(source) {
        return translated.to_string();
    }
    let source_lines: Vec<&str> = source.split('\n').collect();
    let translated_lines: Vec<&str> = translated.split('\n').collect();
    if source_lines.len() > 1 && source_lines.len() == translated_lines.len() {
        return source_lines
            .iter()
            .zip(translated_lines.iter())
            .map(|(src, tr)| apply_line_formatting(src, tr))
            .collect::<Vec<_>>()
            .join("\n");
    }
    apply_line_formatting(source, translated)
}

fn apply_line_formatting(source_line: &str, translated_line: &str) -> String {
    let source_trimmed = source_line.trim_start();
    let prefix = color_prefix_re()
        .find(source_trimmed)
        .map(|m| m.as_str())
        .unwrap_or("");
    let source_end = source_line.trim_end();
    let suffix = color_suffix_re()
        .find(source_end)
        .map(|m| m.as_str())
        .unwrap_or("");

    let mut out = translated_line.to_string();
    let leading_ws = out.len() - out.trim_start().len();
    if !prefix.is_empty() && !out[leading_ws..].starts_with(prefix) {
        out.insert_str(leading_ws, prefix);
    }
    if !suffix.is_empty() && !out.ends_with(suffix) {
        out.push_str(suffix);
    }
    out
}

pub fn strip_tokens(text: &str) -> String {
    let without_tokens = token_re().replace_all(text, " ");
    color_re().replace_all(&without_tokens, "").into_owned()
}

/// Как `strip_tokens`, но токены заменяются не пробелом, а невидимым разделителем:
/// так видно, что «с» в `%1$s§5с` — это суффикс единицы измерения, а не предлог.
fn mask_tokens(text: &str) -> String {
    let without_tokens = token_re().replace_all(text, "\u{FFFC}");
    color_re().replace_all(&without_tokens, "").into_owned()
}

/// Токены перевода должны совпадать с исходником по числу вхождений:
/// потерянный или лишний `%s` роняет клиент при подстановке.
/// Цветовые коды `§x` не проверяются — их переносит `restore_formatting`.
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

/// Мусор от старой обработки `%`-токенов: «50% c% шанс», «в % o футах»,
/// «%CУрон», «%C% заражения». В корректном русском переводе таких сочетаний нет.
pub fn has_token_artifacts(translated: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"%[A-Za-z]%",
            r"|%[A-Z][А-Яа-яЁё]",
            r"|(?:^|[^%])%[ \t]+[A-Za-z](?:[%А-Яа-яЁё]|[ \t]+[А-Яа-яЁё])",
        ))
        .expect("валидная регулярка артефактов")
    });
    re.is_match(translated)
}

fn digit_runs(text: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\d+").expect("валидная регулярка цифр"));
    let mut runs: Vec<String> = re.find_iter(text).map(|m| m.as_str().to_string()).collect();
    runs.sort_unstable();
    runs
}

fn number_word_present(digit: &str, target_lower: &str) -> bool {
    let stems: &[&str] = match digit {
        "0" => &["нол", "нул"],
        "1" => &["один", "одн", "перв"],
        "2" => &["два", "две", "двух", "втор"],
        "3" => &["три", "трёх", "трех", "трет"],
        "4" => &["четыр", "четвер"],
        "5" => &["пять", "пят"],
        "6" => &["шесть", "шест"],
        "7" => &["семь", "сем"],
        "8" => &["восем", "восьм"],
        "9" => &["девять", "девят"],
        _ => return false,
    };
    stems.iter().any(|stem| target_lower.contains(stem))
}

fn last_cyrillic_word(translated: &str) -> Option<String> {
    let masked = mask_tokens(translated);
    let token = masked.trim_end().rsplit(char::is_whitespace).next()?;
    if !token.is_empty()
        && token
            .chars()
            .all(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'))
    {
        Some(token.to_lowercase())
    } else {
        None
    }
}

fn last_english_word(source: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"([A-Za-z]+)[^A-Za-z]*$").expect("регулярка слова"));
    let trimmed = source.trim_end();
    re.captures(trimmed)
        .map(|c| c[1].to_ascii_lowercase())
        .unwrap_or_default()
}

/// Можно ли закончить перевод этим русским словом, если исходник сам
/// заканчивается соответствующим английским предлогом/союзом.
fn source_allows_ending(source_word: &str, target_word: &str) -> bool {
    match source_word {
        "with" => matches!(target_word, "с" | "со"),
        "to" => matches!(target_word, "к" | "ко" | "до" | "в" | "во" | "на" | "для"),
        "of" => matches!(target_word, "из" | "от" | "о" | "об"),
        "in" => matches!(target_word, "в" | "во"),
        "on" => matches!(target_word, "на" | "о" | "об"),
        "at" => matches!(target_word, "в" | "во" | "на" | "у" | "при"),
        "by" => matches!(target_word, "к" | "ко" | "у" | "от" | "на" | "с"),
        "for" => matches!(target_word, "для" | "на" | "за" | "к"),
        "from" => matches!(target_word, "из" | "от" | "с"),
        "and" => matches!(target_word, "и" | "а"),
        "or" => matches!(target_word, "или" | "либо"),
        "nor" => matches!(target_word, "ни" | "и"),
        "but" => matches!(target_word, "но" | "а"),
        "as" => matches!(target_word, "как" | "в"),
        "than" => target_word == "чем",
        "into" => matches!(target_word, "в" | "во"),
        "onto" => target_word == "на",
        "about" => matches!(target_word, "о" | "об" | "про" | "около"),
        "over" => matches!(target_word, "над" | "за" | "через" | "свыше"),
        "under" => target_word == "под",
        "between" => target_word == "между",
        "through" => matches!(target_word, "через" | "сквозь"),
        "without" => target_word == "без",
        "within" => matches!(target_word, "в" | "внутри"),
        "after" => target_word == "после",
        "before" => matches!(target_word, "до" | "перед"),
        "during" => matches!(target_word, "во" | "в" | "при"),
        "per" => matches!(target_word, "в" | "на" | "за"),
        "via" => target_word == "через",
        "not" => target_word == "не",
        "no" => matches!(target_word, "не" | "ни"),
        "except" => target_word == "кроме",
        "including" => target_word == "включая",
        "out" => matches!(target_word, "из" | "вне" | "наружу"),
        // Артикль не переводится, поэтому фрагмент может закончиться предлогом.
        "the" => true,
        _ => false,
    }
}

fn is_dangling_word(word: &str) -> bool {
    matches!(
        word,
        "и" | "а"
            | "но"
            | "или"
            | "либо"
            | "не"
            | "ни"
            | "в"
            | "во"
            | "на"
            | "с"
            | "со"
            | "от"
            | "до"
            | "для"
            | "из"
            | "по"
            | "к"
            | "ко"
            | "о"
            | "об"
            | "про"
            | "без"
            | "через"
            | "между"
            | "под"
            | "над"
            | "при"
            | "за"
            | "у"
            | "как"
            | "чем"
            | "перед"
            | "около"
            | "после"
            | "вокруг"
            | "вдоль"
            | "вместо"
            | "кроме"
            | "среди"
            | "ради"
            | "сквозь"
            | "согласно"
            | "благодаря"
            | "несмотря"
    )
}

fn punct_group(c: char) -> Option<&'static str> {
    match c {
        '-' | '—' | '–' => Some("dash"),
        ',' => Some("comma"),
        ';' => Some("semicolon"),
        ':' => Some("colon"),
        '(' => Some("lparen"),
        '[' => Some("lbracket"),
        '{' => Some("lbrace"),
        _ => None,
    }
}

/// Признаки обрыва перевода: хвостовой пробел там, где его не было; потерянные
/// цифры исходника; висячий предлог/союз или обрывочная пунктуация в конце.
pub fn looks_truncated(source: &str, translated: &str) -> bool {
    let source_tail_ws = source.chars().last().is_some_and(char::is_whitespace);
    let translated_tail_ws = translated.chars().last().is_some_and(char::is_whitespace);
    if translated_tail_ws && !source_tail_ws {
        return true;
    }

    let source_visible = strip_tokens(source);
    let translated_visible = strip_tokens(translated);
    let mut target_digits = digit_runs(&translated_visible);
    let target_lower = translated_visible.to_lowercase();
    for run in digit_runs(&source_visible) {
        if let Some(pos) = target_digits.iter().position(|digit| digit == &run) {
            target_digits.remove(pos);
        } else if !(run.len() == 1 && number_word_present(&run, &target_lower)) {
            return true;
        }
    }

    let source_trimmed = source.trim_end();
    let translated_trimmed = translated.trim_end();
    let source_word = last_english_word(source_trimmed);
    let single_source_word = source_trimmed.split_whitespace().count() == 1;
    if let Some(target_word) = last_cyrillic_word(translated_trimmed) {
        if is_dangling_word(&target_word)
            && !(single_source_word && matches!(source_word.as_str(), "a" | "an" | "the" | "i"))
            && !source_allows_ending(&source_word, &target_word)
        {
            return true;
        }
    }

    let source_punct = source_trimmed.chars().last().and_then(punct_group);
    let translated_punct = translated_trimmed.chars().last().and_then(punct_group);
    if let Some(translated_group) = translated_punct {
        if source_punct != Some(translated_group) {
            return true;
        }
    }

    false
}

pub(crate) fn has_cyrillic(text: &str) -> bool {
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
    fn protects_printf_and_strips_colors() {
        let source = "§aHello %s, you have %1$d apples";
        let (text, toks) = protect(source);
        assert_eq!(text, "Hello [[0]], you have [[1]] apples");
        assert_eq!(toks, vec!["%s".to_string(), "%1$d".to_string()]);
        let restored = restore(&text, &toks).unwrap();
        assert_eq!(restored, "Hello %s, you have %1$d apples");
        assert_eq!(restore_formatting(source, &restored), source);
    }

    #[test]
    fn percent_in_plain_text_is_not_a_token() {
        for source in [
            "25% chance of an extra portion from Cooking Pan and Cooking Pot",
            "50% chance of glowing or wither",
            "• +50% Lightning/Thunder Damage",
            "Decreases your damage by 5% per level",
            "Sheep have a 50%chance to regrow wool",
        ] {
            let (payload, tokens) = protect(source);
            assert!(tokens.is_empty(), "ложный токен в {source:?}: {tokens:?}");
            assert_eq!(payload, source);
        }
        assert!(tokens_balanced(
            "25% chance of an extra portion",
            "25% шанс дополнительной порции"
        ));
        assert!(tokens_balanced(
            "Decreases your damage by 5% per level",
            "Уменьшает урон на 5% за уровень"
        ));
    }

    #[test]
    fn custom_percent_placeholders_are_hard_tokens() {
        let source = "%COST%: You take %TAKEN_DAMAGE% extra damage";
        let (payload, tokens) = protect(source);
        assert_eq!(payload, "[[0]]: You take [[1]] extra damage");
        assert_eq!(tokens, vec!["%COST%", "%TAKEN_DAMAGE%"]);
        assert!(tokens_balanced(
            source,
            "%COST%: Вы получаете %TAKEN_DAMAGE% дополнительного урона"
        ));
        assert!(!tokens_balanced(
            source,
            "%CУрон от внешних источников: %TАКЕН_УРОН% e дополнительный урон"
        ));
    }

    #[test]
    fn formats_with_precision_and_width_still_work() {
        let (_, tokens) = protect("Value: %.2f%% (%02d)");
        assert_eq!(tokens, vec!["%.2f", "%%", "%02d"]);
    }

    #[test]
    fn color_codes_are_restored_from_source() {
        let source = "§7Charging Time (2:00)";
        let (payload, tokens) = protect(source);
        assert_eq!(payload, "Charging Time (2:00)");
        assert!(tokens.is_empty());
        let translated = restore("Время зарядки (2:00)", &tokens).unwrap();
        assert_eq!(
            restore_formatting(source, &translated),
            "§7Время зарядки (2:00)"
        );

        let source = "§cSettings in here cannot be edited while your game is open to LAN.§r";
        assert_eq!(
            restore_formatting(source, "Настройки нельзя менять в LAN."),
            "§cНастройки нельзя менять в LAN.§r"
        );
        // Если модель сама сохранила код, второй раз он не добавляется.
        assert_eq!(restore_formatting("§cТекст§r", "§cТекст§r"), "§cТекст§r");
    }

    #[test]
    fn color_codes_are_restored_per_line() {
        let source = "§6True:§r Minecraft renders fog.\n§6False:§r disables fog.";
        let translated = "Правда: Minecraft рисует туман.\nЛожь: отключает туман.";
        assert_eq!(
            restore_formatting(source, translated),
            "§6Правда: Minecraft рисует туман.\n§6Ложь: отключает туман."
        );
    }

    #[test]
    fn invented_markers_are_removed_when_source_has_no_tokens() {
        assert_eq!(
            restore("Каждые [[0]] тактов [[1]] назад", &[]).as_deref(),
            Some("Каждые тактов назад")
        );
        assert_eq!(
            restore("[[0]] Каждые тактов", &[]).as_deref(),
            Some("Каждые тактов")
        );
        assert_eq!(
            restore("Каждые[[0]]тактов", &[]).as_deref(),
            Some("Каждые тактов")
        );
        let book = "§8[[Следующая запись]]§0\nТекст";
        assert_eq!(restore(book, &[]).as_deref(), Some(book));
    }

    #[test]
    fn extra_marker_with_real_tokens_is_still_rejected() {
        let tokens = vec!["%s".to_string()];
        assert_eq!(restore("Привет [[0]] и [[9]]", &tokens), None);
        assert_eq!(
            restore("Привет [[0]]", &tokens).as_deref(),
            Some("Привет %s")
        );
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
    fn protects_quest_braces_formatting_and_literal_newlines() {
        let source = "&7Holystone&r Sword \\n\\nUse {image:atm:textures/a.png width:200 height:100 align:center} {@pagebreak} {atm9.quest.foo}";
        let (guarded, toks) = protect(source);
        assert_eq!(
            toks,
            vec![
                "&7".to_string(),
                "&r".to_string(),
                "\\n".to_string(),
                "\\n".to_string(),
                "{image:atm:textures/a.png width:200 height:100 align:center}".to_string(),
                "{@pagebreak}".to_string(),
                "{atm9.quest.foo}".to_string(),
            ]
        );
        assert_eq!(
            guarded,
            "[[0]]Holystone[[1]] Sword [[2]][[3]]Use [[4]] [[5]] [[6]]"
        );
        let restored = restore(&guarded, &toks).unwrap();
        assert_eq!(restored, source);
        assert!(tokens_balanced(source, &restored));
        // Потеря литерального `\n` или кода формата — перевод не принимается.
        assert!(!tokens_balanced(
            "Line one\\nLine two",
            "Строка один\nСтрока два"
        ));
        assert!(!tokens_balanced("&7Sword&r", "&7Меч"));
        // Обычный амперсанд в тексте не становится токеном.
        let (plain, plain_toks) = protect("Tom & Jerry");
        assert!(plain_toks.is_empty(), "{plain_toks:?}");
        assert_eq!(plain, "Tom & Jerry");
    }

    #[test]
    fn detects_token_artifacts() {
        for bad in [
            "Овцы имеют 50% c% шанс мгновенно отрастить шерсть.",
            "На каком расстоянии вы можете видеть, в % o футах",
            "%CУрон от внешних источников",
            "%C% заражения: пробуждение",
            "Время выполнения % fили потоков",
            "% Nественное исцеление",
        ] {
            assert!(has_token_artifacts(bad), "не замечен артефакт: {bad}");
        }
        for good in [
            "Овцы имеют 50% шанс мгновенно отрастить шерсть.",
            "На каком расстоянии вы можете видеть, в % от дальности рендера",
            "%sРезультаты археологических исследований",
            "Шанс 100% XP",
            "Значение: %.2f%%",
        ] {
            assert!(!has_token_artifacts(good), "ложный артефакт: {good}");
        }
    }

    #[test]
    fn detects_truncated_translations() {
        assert!(looks_truncated(
            "Increase esoteric edge damage by 5 percent.",
            "Увеличьте урон от "
        ));
        assert!(looks_truncated(
            "Increase esoteric edge damage by 5 percent.",
            "Увеличьте урон от"
        ));
        assert!(looks_truncated("Spider Calcite Carving", "Блоки из"));
        assert!(looks_truncated(
            "Ice Drag Multi Part 3",
            "Многочастотный лед"
        ));
        assert!(looks_truncated(
            "so you only need to blacklist biomes with the Swamp category",
            "поэтому вам нужно только запретить биомы с категорией «Болото»,"
        ));
        assert!(looks_truncated(
            "The height at which particles are considered to be spawning above clouds. When set to 0",
            "Высота, при которой частицы считаются создающимися над облаками."
        ));
    }

    #[test]
    fn accepts_legitimate_endings_and_number_words() {
        assert!(!looks_truncated(
            "Sheep have a 50% chance to instantly regrow their wool.",
            "Овцы имеют 50% шанс мгновенно отрастить свою шерсть."
        ));
        assert!(!looks_truncated(
            "It won 2 world wars",
            "Победил в двух мировых войнах"
        ));
        assert!(!looks_truncated("Start with", "Начать с"));
        assert!(!looks_truncated("Applies to", "Применяется к"));
        assert!(!looks_truncated("From", "От"));
        assert!(!looks_truncated("To", "Для"));
        assert!(!looks_truncated("A", "А"));
        assert!(!looks_truncated("In and Out", "В и из"));
        assert!(!looks_truncated("in order to access the", "для доступа к"));
        assert!(!looks_truncated(
            "Remove All Advancements Except",
            "Удалить все достижения, кроме"
        ));
        assert!(!looks_truncated("Front:", "Перед:"));
        assert!(!looks_truncated("- Structures -", "— Структуры —"));
        assert!(!looks_truncated("Component:", "Компонент:"));
        assert!(!looks_truncated("%s blocks/s", "%s блоков/с"));
        assert!(!looks_truncated(
            "§5Cooldown: §6%1$s§5s",
            "§5Время перезарядки: §6%1$s§5с"
        ));
        assert!(!looks_truncated(
            "Modded Elements (Post)...",
            "Модифицированные элементы (После)..."
        ));
        assert!(!looks_truncated("Welcome to ", "Добро пожаловать в "));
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
        assert!(needs_translation("§7Charging Time (2:00)", true));
        assert!(!needs_translation("§7Время зарядки (2:00)", true));
    }
}
