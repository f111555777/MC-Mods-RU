//! Минимальный парсер и сериализатор SNBT в диалекте FTB Library.
//!
//! Нужен для квестов FTB Quests: современный формат (`lang/*.snbt`) и
//! legacy-главы 1.20.1 (`chapters/*.snbt`). Задача парсера — не восстановить
//! NBT-типы, а точно прочитать текст и сохранить позиции строковых литералов,
//! чтобы legacy-файлы можно было править точечно, не переписывая остальное.
//!
//! Правила диалекта повторяют `dev.ftb.mods.ftblibrary.snbt.SNBTParser`:
//! - строки, начинающиеся с `//` или `#`, считаются комментариями и удаляются;
//! - составные теги: `{ key: value ... }`, запятые и переводы строк необязательны;
//! - списки: `[a, b]`, массивы: `[I; 1, 2]`, `[L; ...]`, `[B; ...]`;
//! - строки в двойных или одинарных кавычках с экранированием `\"`, `\\`,
//!   `\t`, `\b`, `\n`, `\r`, `\f`;
//! - сырые токены (числа, `true`/`false`, id без кавычек) сохраняются как есть.

use anyhow::{Result, anyhow, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Plain,
    ByteArray,
    IntArray,
    LongArray,
}

/// Значение SNBT. Сырые (незакавыченные) токены хранятся строкой как в файле:
/// так числа с суффиксами (`3d`, `2L`, `8E2`) и `true/false` переживают
/// повторную запись без потери точности.
#[derive(Clone, Debug, PartialEq)]
pub enum Snbt {
    Compound(Vec<(String, Node)>),
    List(ListKind, Vec<Node>),
    Quoted(String),
    Raw(String),
}

/// Значение вместе с байтовыми границами в исходном тексте (`start..end`).
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub value: Snbt,
    pub start: usize,
    pub end: usize,
}

impl Snbt {
    /// Текст значения: строка в кавычках или сырой токен, не являющийся
    /// числом/булевым/специальным словом. Для остальных типов — `None`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Snbt::Quoted(s) => Some(s.as_str()),
            Snbt::Raw(s) if !is_non_text_word(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

impl Node {
    pub fn as_text(&self) -> Option<&str> {
        self.value.as_text()
    }
}

fn is_non_text_word(token: &str) -> bool {
    matches!(
        token,
        "true" | "false" | "null" | "end" | "END" | "NaN" | "NaNd" | "NaNf"
    ) || is_number_literal(token)
}

/// Похож ли токен на число SNBT (включая суффиксы `b/s/l/f/d` и экспоненту).
fn is_number_literal(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "infinity" | "+infinity" | "-infinity" | "infinityf" | "infinityd"
    ) {
        return true;
    }
    let mut candidates: Vec<&str> = vec![lower.as_str()];
    let last = lower.as_bytes()[lower.len() - 1];
    if lower.len() > 1 && matches!(last, b'b' | b's' | b'l' | b'f' | b'd') {
        candidates.push(&lower[..lower.len() - 1]);
    }
    candidates
        .iter()
        .any(|c| c.parse::<i64>().is_ok() || c.parse::<u64>().is_ok() || c.parse::<f64>().is_ok())
}

/// Заменяет комментарные строки (`// ...`, `# ...`) пробелами, сохраняя длину
/// и переводы строк: позиции байтов остаются такими же, как в оригинале.
/// Это повторяет предобработку `SNBTParser` (он выбрасывает такие строки).
pub fn blank_comments(text: &str) -> Vec<u8> {
    let mut out = text.as_bytes().to_vec();
    let mut line_start = 0usize;
    while line_start < out.len() {
        let line_end = out[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|offset| line_start + offset)
            .unwrap_or(out.len());
        let mut first = line_start;
        while first < line_end && out[first].is_ascii_whitespace() {
            first += 1;
        }
        let is_comment = first < line_end
            && (out[first] == b'#'
                || (out[first] == b'/' && first + 1 < line_end && out[first + 1] == b'/'));
        if is_comment {
            for byte in &mut out[first..line_end] {
                if *byte != b'\r' {
                    *byte = b' ';
                }
            }
        }
        line_start = line_end + 1;
    }
    out
}

pub fn parse(text: &str) -> Result<Node> {
    let bytes = blank_comments(text);
    let mut parser = Parser {
        bytes: &bytes,
        pos: 0,
    };
    parser.skip_ws();
    let first = parser
        .peek()
        .ok_or_else(|| anyhow!("пустой SNBT-документ"))?;
    let node = parser.parse_value(first)?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        bail!("SNBT: лишние данные после значения (байт {})", parser.pos);
    }
    Ok(node)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

fn is_simple_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+') || b >= 0x80
}

// `read_word` ждёт, что первый байт уже пропущен (`pos` указывает на второй).

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b <= b' ' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Следующий значимый байт (пробелы пропускаются), позиция остаётся на нём.
    fn next_non_ws(&mut self) -> Option<u8> {
        self.skip_ws();
        self.peek()
    }

    fn parse_value(&mut self, first: u8) -> Result<Node> {
        let start = self.pos;
        let value = match first {
            b'{' => {
                self.pos += 1;
                self.parse_compound()?
            }
            b'[' => {
                self.pos += 1;
                self.parse_collection()?
            }
            b'"' | b'\'' => {
                self.pos += 1;
                Snbt::Quoted(self.read_quoted(first)?)
            }
            _ => {
                if !is_simple_byte(first) {
                    bail!(
                        "SNBT: неожиданный символ '{}' (байт {})",
                        first as char,
                        start
                    );
                }
                self.pos += 1;
                Snbt::Raw(self.read_word()?)
            }
        };
        Ok(Node {
            value,
            start,
            end: self.pos,
        })
    }

    fn read_word(&mut self) -> Result<String> {
        let start = self.pos - 1;
        while let Some(b) = self.peek() {
            if is_simple_byte(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            bail!("SNBT: пустой токен (байт {start})");
        }
        String::from_utf8(self.bytes[start..self.pos].to_vec())
            .map_err(|_| anyhow!("SNBT: невалидный UTF-8 в токене (байт {start})"))
    }

    fn read_quoted(&mut self, stop: u8) -> Result<String> {
        let mut out: Vec<u8> = Vec::new();
        loop {
            let b = self
                .bump()
                .ok_or_else(|| anyhow!("SNBT: строка не закрыта (кавычка {})", stop as char))?;
            if b == b'\n' {
                bail!("SNBT: перевод строки внутри строкового литерала");
            } else if b == b'\\' {
                let esc = self
                    .bump()
                    .ok_or_else(|| anyhow!("SNBT: экранирование оборвано в конце файла"))?;
                match esc {
                    b'"' => out.push(b'"'),
                    b'\'' => out.push(b'\''),
                    b'\\' => out.push(b'\\'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b'f' => out.push(0x0c),
                    // Неизвестное экранирование читаем мягче FTB: символ сохраняем.
                    other => out.push(other),
                }
            } else if b == stop {
                break;
            } else {
                out.push(b);
            }
        }
        String::from_utf8(out).map_err(|_| anyhow!("SNBT: невалидный UTF-8 в строке"))
    }

    fn parse_compound(&mut self) -> Result<Snbt> {
        let mut entries: Vec<(String, Node)> = Vec::new();
        loop {
            let Some(c) = self.next_non_ws() else {
                bail!("SNBT: составной тег не закрыт '}}'");
            };
            if c == b'}' {
                self.pos += 1;
                return Ok(Snbt::Compound(entries));
            }
            if c == b',' {
                self.pos += 1;
                continue;
            }
            let key = if c == b'"' || c == b'\'' {
                self.pos += 1;
                self.read_quoted(c)?
            } else {
                self.pos += 1;
                self.read_word()?
            };
            if key.is_empty() {
                bail!("SNBT: пустой ключ (байт {})", self.pos);
            }
            let Some(colon) = self.next_non_ws() else {
                bail!("SNBT: после ключа «{key}» ожидалось ':'");
            };
            if colon != b':' && colon != b'=' {
                bail!(
                    "SNBT: после ключа «{key}» ожидалось ':', найдено '{}'",
                    colon as char
                );
            }
            self.pos += 1;
            let Some(first) = self.next_non_ws() else {
                bail!("SNBT: у ключа «{key}» нет значения");
            };
            let value = self.parse_value(first)?;
            entries.push((key, value));
        }
    }

    fn parse_collection(&mut self) -> Result<Snbt> {
        // Массив: `[I; ...]`, `[L; ...]`, `[B; ...]` (регистр не важен).
        let saved = self.pos;
        if let (Some(a), Some(b)) = (self.next_non_ws(), {
            self.pos += 1;
            self.peek()
        }) {
            if b == b';' && matches!(a, b'I' | b'i' | b'L' | b'l' | b'B' | b'b') {
                self.pos += 2;
                let kind = match a.to_ascii_lowercase() {
                    b'i' => ListKind::IntArray,
                    b'l' => ListKind::LongArray,
                    _ => ListKind::ByteArray,
                };
                let mut items = Vec::new();
                loop {
                    let Some(c) = self.next_non_ws() else {
                        bail!("SNBT: массив не закрыт ']'");
                    };
                    if c == b']' {
                        self.pos += 1;
                        return Ok(Snbt::List(kind, items));
                    }
                    if c == b',' {
                        self.pos += 1;
                        continue;
                    }
                    items.push(self.parse_value(c)?);
                }
            }
        }
        self.pos = saved;
        let mut items = Vec::new();
        loop {
            let Some(c) = self.next_non_ws() else {
                bail!("SNBT: список не закрыт ']'");
            };
            if c == b']' {
                self.pos += 1;
                return Ok(Snbt::List(ListKind::Plain, items));
            }
            if c == b',' {
                self.pos += 1;
                continue;
            }
            items.push(self.parse_value(c)?);
        }
    }
}

/// Экранирует строку в двойных кавычках, как `SNBTUtils.quoteAndEscape`.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{000c}' => out.push_str("\\f"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Простой для SNBT токен: буквы/цифры/`. _ - +` без пробелов и кавычек.
pub fn is_simple_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

/// Пишет ключ: простые ключи (в том числе `quest.0A1B.title`) — без кавычек.
pub fn write_key(out: &mut String, key: &str) {
    if is_simple_token(key) {
        out.push_str(key);
    } else {
        out.push_str(&quote(key));
    }
}

/// Сериализует значение в многострочном стиле FTB Library.
#[cfg(test)]
pub fn write_node(out: &mut String, node: &Node) {
    write_value(out, &node.value);
}

#[cfg(test)]
pub fn write_value(out: &mut String, value: &Snbt) {
    match value {
        Snbt::Compound(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (key, child) in entries {
                out.push('\t');
                write_key(out, key);
                out.push_str(": ");
                write_value(out, &child.value);
                out.push('\n');
            }
            out.push('}');
        }
        Snbt::List(kind, items) => {
            match kind {
                ListKind::Plain => out.push('['),
                ListKind::ByteArray => out.push_str("[B; "),
                ListKind::IntArray => out.push_str("[I; "),
                ListKind::LongArray => out.push_str("[L; "),
            }
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_value(out, &item.value);
            }
            out.push(']');
        }
        Snbt::Quoted(text) => out.push_str(&quote(text)),
        Snbt::Raw(raw) => out.push_str(raw),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(text: &str) -> String {
        let node = parse(text).expect("parse");
        let mut out = String::new();
        write_node(&mut out, &node);
        out
    }

    #[test]
    fn parses_ftb_lang_file_with_dotted_keys_and_lists() {
        let text = "{\n\tchapter.0E81CBCD6B1D1895.title: \"Apothic Spawners\"\n\tchapter.0E81CBCD6B1D1895.chapter_subtitle: [\"And Other Spawners\"]\n\tquest.ABC.quest_desc: [\n\t\t\"First line\",\n\t\t\"Second \\\"quoted\\\" line\"\n\t]\n}\n";
        let node = parse(text).unwrap();
        let Snbt::Compound(entries) = &node.value else {
            panic!("root must be compound");
        };
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].0, "chapter.0E81CBCD6B1D1895.title");
        assert_eq!(entries[0].1.value, Snbt::Quoted("Apothic Spawners".into()));
        let Snbt::List(kind, items) = &entries[1].1.value else {
            panic!("list expected");
        };
        assert_eq!(*kind, ListKind::Plain);
        assert_eq!(items[0].as_text(), Some("And Other Spawners"));
        let Snbt::List(_, desc) = &entries[2].1.value else {
            panic!("list expected");
        };
        assert_eq!(desc.len(), 2);
        assert_eq!(desc[1].as_text(), Some("Second \"quoted\" line"));
    }

    fn strip(node: &Node) -> Snbt {
        match &node.value {
            Snbt::Compound(entries) => Snbt::Compound(
                entries
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            Node {
                                value: strip(v),
                                start: 0,
                                end: 0,
                            },
                        )
                    })
                    .collect(),
            ),
            Snbt::List(kind, items) => Snbt::List(
                *kind,
                items
                    .iter()
                    .map(|v| Node {
                        value: strip(v),
                        start: 0,
                        end: 0,
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[test]
    fn preserves_numbers_comments_and_escapes_on_roundtrip() {
        let text = "// comment line\n# another comment\n{\n\tpos: [1.5d, -2.0d, 3]\n\tcount: 5\n\tbig: 123456789012L\n\tflag: true\n\tempty: { }\n\tname: \"Logs \\\\& Saplings\"\n\tarr: [I; 1, 2, 3]\n}\n";
        let parsed = parse(text).unwrap();
        assert_eq!(
            strip(&parsed),
            Snbt::Compound(vec![
                (
                    "pos".into(),
                    Node {
                        value: Snbt::List(
                            ListKind::Plain,
                            vec![
                                Node {
                                    value: Snbt::Raw("1.5d".into()),
                                    start: 0,
                                    end: 0
                                },
                                Node {
                                    value: Snbt::Raw("-2.0d".into()),
                                    start: 0,
                                    end: 0
                                },
                                Node {
                                    value: Snbt::Raw("3".into()),
                                    start: 0,
                                    end: 0
                                },
                            ]
                        ),
                        start: 0,
                        end: 0
                    }
                ),
                (
                    "count".into(),
                    Node {
                        value: Snbt::Raw("5".into()),
                        start: 0,
                        end: 0
                    }
                ),
                (
                    "big".into(),
                    Node {
                        value: Snbt::Raw("123456789012L".into()),
                        start: 0,
                        end: 0
                    }
                ),
                (
                    "flag".into(),
                    Node {
                        value: Snbt::Raw("true".into()),
                        start: 0,
                        end: 0
                    }
                ),
                (
                    "empty".into(),
                    Node {
                        value: Snbt::Compound(vec![]),
                        start: 0,
                        end: 0
                    }
                ),
                (
                    "name".into(),
                    Node {
                        value: Snbt::Quoted("Logs \\& Saplings".into()),
                        start: 0,
                        end: 0
                    }
                ),
                (
                    "arr".into(),
                    Node {
                        value: Snbt::List(
                            ListKind::IntArray,
                            vec![
                                Node {
                                    value: Snbt::Raw("1".into()),
                                    start: 0,
                                    end: 0
                                },
                                Node {
                                    value: Snbt::Raw("2".into()),
                                    start: 0,
                                    end: 0
                                },
                                Node {
                                    value: Snbt::Raw("3".into()),
                                    start: 0,
                                    end: 0
                                },
                            ]
                        ),
                        start: 0,
                        end: 0
                    }
                ),
            ])
        );
        let written = roundtrip(text);
        assert!(!written.contains("// comment line"));
        assert!(written.contains("[I; 1, 2, 3]"));
        let reparsed = parse(&written).unwrap();
        assert_eq!(strip(&parsed), strip(&reparsed));
    }

    #[test]
    fn tracks_spans_for_surgical_replacement() {
        let text = "{\n\ttitle: \"Hello\"\n\tquests: [\n\t\t{ description: [\"Line one\", 'Line two'] }\n\t]\n}\n";
        let root = parse(text).unwrap();
        let Snbt::Compound(entries) = &root.value else {
            panic!()
        };
        let (_, title) = &entries[0];
        assert_eq!(&text[title.start..title.end], "\"Hello\"");
        let Snbt::List(_, items) = &entries[1].1.value else {
            panic!()
        };
        let Snbt::Compound(first_quest) = &items[0].value else {
            panic!()
        };
        let Snbt::List(_, lines) = &first_quest[0].1.value else {
            panic!()
        };
        assert_eq!(&text[lines[0].start..lines[0].end], "\"Line one\"");
        assert_eq!(&text[lines[1].start..lines[1].end], "'Line two'");
        assert_eq!(lines[1].as_text(), Some("Line two"));
    }

    #[test]
    fn rejects_unclosed_structures() {
        assert!(parse("{\n\tkey: \"value\"\n").is_err());
        assert!(parse("{\n\tkey: [\"a\"\n}").is_err());
        assert!(parse("{\n\tkey: \"a\nb\"\n}").is_err());
        assert!(parse("not-valid").is_ok()); // сырой токен — валидное значение
        assert!(parse("").is_err());
    }

    #[test]
    fn raw_text_tokens_are_told_apart_from_numbers_and_booleans() {
        assert_eq!(parse("minecraft").unwrap().as_text(), Some("minecraft"));
        assert_eq!(parse("12").unwrap().as_text(), None);
        assert_eq!(parse("3.5d").unwrap().as_text(), None);
        assert_eq!(parse("-7L").unwrap().as_text(), None);
        assert_eq!(parse("true").unwrap().as_text(), None);
        assert_eq!(parse("1.2E-4").unwrap().as_text(), None);
        assert_eq!(parse("Create").unwrap().as_text(), Some("Create"));
    }

    #[test]
    fn comment_lines_are_blanked_without_moving_offsets() {
        let text = "// header\n{\n\t# note\n\ttitle: \"Hi\"\n}\n";
        let blanked = blank_comments(text);
        assert_eq!(blanked.len(), text.len());
        assert!(blanked.starts_with(b"         \n"));
        let node = parse(text).unwrap();
        let Snbt::Compound(entries) = &node.value else {
            panic!()
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "title");
        assert_eq!(&text[entries[0].1.start..entries[0].1.end], "\"Hi\"");
    }

    #[test]
    fn quote_escapes_control_characters_and_quotes() {
        assert_eq!(quote("a\"b\\c\nd\te"), "\"a\\\"b\\\\c\\nd\\te\"");
        let parsed = parse(&quote("a\"b\\c\nd\te")).unwrap();
        assert_eq!(parsed.value, Snbt::Quoted("a\"b\\c\nd\te".into()));
    }
}
