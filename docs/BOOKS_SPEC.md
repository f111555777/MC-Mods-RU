# Перевод книг Patchouli — спека для исполнителя

> [!NOTE]
> **Статус:** ✅ реализовано 24.12.2026. Спайк подтверждён в игре 20.12.2026 (Apotheosis,
> категория «Adventure Module» — ресурспак с `ru_ru`-страницей перекрыл en_us).
> Итоги и отличия от плана — в разделе [«Статус реализации»](#статус-реализации-24122026).

## Доказано

- Ресурспак с `assets/<mod>/patchouli_books/<book>/ru_ru/<rel>.json` перекрывает `en_us` — книга читается по-русски.
- `book.json` лежит в `data/` и содержит **lang-ключи** (`book.apotheosis.name`), т.е. заголовок книги уже переводится текущим lang-пайплайном. `macros` в Apotheosis уже содержат RU-варианты (`$(кванты)` и т.п.).
- Масштаб: Apotheosis 1.20.1-7.4.8 — 133 JSON-страницы en_us, Ars Nouveau 4.12.7 — 281.

## Цель

Приложение кладёт в **тот же** ресурспак, что и lang-файлы, зеркальное дерево `ru_ru`-страниц книг. Один чекбокс в настройках. Без новой архитектуры: сканирование, перевод, кэш, отмена — те же.

## Пути

- В jar: `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json`
- В паке: `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>.json`

## Что переводить

Белый список ключей на любой глубине JSON:

`name`, `description`, `title`, `text`, `extra_text`, `link_text`, `subtitle`, `landing_text`

Всё остальное не трогать, в том числе `macros` (и ключи, и значения), `icon`, `flag`, `category`, `type`, `item`, `recipe`/`recipe2`, `entity`, `images`, `url`, `advancement`, `trigger`, `entries`, `multiblock`, `anchor`, `sortnum`, `x`, `y`, `priority`, `secret`, `turnin`, `book_texture`, `model`, `creative_tab`, `use_blocky_font`, `show_progress`, `use_resource_pack`, `i18n`, `*_color`.

Значение пропускается, если:

- пустое или `needs_translation() == false`;
- без пробелов и содержит `:` или `.` — это id или lang-ключ (`book.apotheosis.name`, `patchouli:text`, `apotheosis:adventure`);
- уже содержит кириллицу.

## Токены

`src/text.rs::token_re()` сейчас **не** покрывает Patchouli-токены. Добавить альтернативу:

```
\$\([^)]{0,60}\)
```

Одна правка — работает и для lang (там `$(` почти не встречается, а если встречается, защита корректна). Проверить на:

`$(4)Deadly Module$()`, `$(p)`, `$(br2)`, `$(#3DB53D)`, `$(l:apotheosis:adventure/affix_loot)`, `$(кванты)`, `$(item.tipped)`.

`restore()` уже возвращает `None`, если модель потеряла маркер → Miss и повтор, как в lang. В `judge()` (translate.rs:844) добавить проверку для книг: число `\n` в переводе должно совпадать с исходником, иначе Miss.

## Сканирование

`src/scan.rs::scan_jar` — после lang-цикла вызвать `books::scan(&mut archive)`. JSON не хранить, считать только:

- `ModEntry.book_pages: usize` — страниц с переводимыми строками;
- `ModEntry.book_strings: usize`, `ModEntry.book_todo: usize` — для UI.

Пропускать целиком:

- если в jar уже есть `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>` — человеческий перевод не перезаписываем;
- если `data/<ns>/patchouli_books/<book>/book.json` содержит `"use_resource_pack": false` — страницы такой книги лежат в `data/`, ресурспак их не перекроет.

## Перевод

Новый модуль `src/books.rs`:

1. `pub fn translate_selected(...)` — для каждого выбранного мода заново открыть jar (полный путь хранится в `ModEntry.source_path`), читать страницы по одной, `serde_json::Value`, обойти, перевести строки из белого списка, записать обратно, `to_string_pretty`, вернуть файлы для пака (`Result<Option<BookTranslation>>`, `None` — отмена).
2. Переиспользовать `translate.rs::request_many` и `judge` — сделать их `pub(crate)`, не копировать retry-логику.
3. Батчи: одна страница на запрос (2–4 КБ), либо по `char_budget` как в lang.
4. Промпт: `build_prompt` + два правила для книг: (а) сохраняй маркеры `[[n]]`; (б) перевод не длиннее оригинала — текст страницы Patchouli при переполнении обрезается.
5. Кэш общий с lang: ключ — исходная строка.
6. Отмена и лог — как в lang-цикле (`cancel.load`, `Event::Log`).

## Запись пака

`src/pack.rs`: новая функция

```rust
pub fn append_entries(path: &Path, files: &[(String, Vec<u8>)]) -> Result<PathBuf>
```

Копирует zip как `update_resource_pack` (tmp + rename + .bak), заменяет/добавляет переданные пути, `pack.mcmeta` не трогает.

Вызов в `translate.rs::run_job_inner` после записи lang-пака, только если `files` не пуст. Учесть обе ветки: `update_resource_pack` (существующий пак) и `write_resource_pack` (новый).

## Настройки и отчёт

- `settings.rs`: `pub books: bool`, default `true`, `#[serde(default = "default_true")]`; чекбокс «Переводить книги Patchouli». Выключен — `books::scan` не вызывается.
- `Outcome` + `report.json`: `book_pages`, `book_strings`; в UI строка «Книги: N страниц, M строк».

## Тесты

1. `text.rs`: `protect("$(4)Deadly$() и $(p)")` → `restore` даёт исходник.
2. `books.rs`: страница с `name`, `description`, `icon`, `flag` — меняются только name/description, icon/flag идентичны.
3. `books.rs`: `book.apotheosis.name` и `patchouli:text` не попадают в очередь.
4. Фейковый jar: пак содержит `assets/demo/patchouli_books/demo/ru_ru/categories/x.json`, JSON валиден, `icon` не изменён.
5. jar с готовым `ru_ru`-файлом — файл не перезаписан.
6. `cargo test` зелёный, существующие 42 теста не сломаны.

## Известные ограничения (не решать сейчас)

- Литеральный (не ключ) `landing_text`/`name` в `book.json` останется английским: файл в `data/`, ресурспак его не перекрывает.
- Книги с `use_resource_pack: false` и книги 1.16–1.18 (страницы в `data/`) не поддерживаются.
- Переполнение страниц: русский длиннее, Patchouli обрезает. Смягчение — правило промпта; разбиение страниц не делать.
- GuideME и другие форматы книг — вне рамок.
- Переводы книг живут в общем JSON-кэше (`translations.json`) и чистятся вместе с ним при смене модели/промпта; в SQLite-библиотеку `library.db` они не записываются (в спеке не требовалось).

## Статус реализации (24.12.2026)

- [x] `token_re` защищает `$(...)`; тест `protects_patchouli_syntax`.
- [x] `books::scan`: страницы без готового `ru_ru`, включённые книги (`use_resource_pack != false`),
      только страницы с переводимыми строками; счётчики в `ModEntry` и UI (столбец «Книги»,
      строка «Книги: N страниц, M строк · к переводу K стр.»).
- [x] `books::translate_selected` / `translate_with`: белый список ключей, обход `macros` и
      служебных поддеревьев, общий кэш с lang, батчи по `batch_size` и 4200 символов, отмена,
      логи, `judge(book = true)` с проверкой числа `\n` (`Miss::LineBreaks` — «сбиты переводы строк»).
- [x] `pack::append_entries` + `write_pack_skeleton` (пак только с `pack.mcmeta` для книг без lang),
      вызов после сборки/дописывания lang-пака.
- [x] `settings.books` (по умолчанию `true`), чекбокс «Переводить книги Patchouli» с пересканом,
      `Outcome` и `report.json` (`book_pages`, `book_strings`), CLI `--scan`/`--run`/`--dry-run`.
- [x] Тесты: `whitelist_changes_only_text_fields`, `ids_and_lang_keys_are_not_queued`,
      `cyrillic_inside_macro_token_does_not_skip_english_prose`, `macros_subtree_is_untouched`,
      `page_paths_are_validated`, `fake_jar_is_scanned_and_packed`, `cache_hit_skips_model_call`,
      `judge_book_rejects_changed_line_breaks`, `books_only_jar_is_scanned_only_when_books_enabled`,
      `append_entries_preserves_replaces_and_adds`, `books_flag_is_read_from_config`.
      Всего **82/82** теста.
- [ ] Прогон на Apotheosis (133 страницы) и проверка книги в игре — после сборки тестовой сборки.

Отличия от плана (в пользу надёжности):

- Книги переоткрываются по `ModEntry.source_path`, а не по `file_name`.
- Кэш-хит для книги принимается только при совпадении числа `\n` с исходником.
- Русские имена макросов внутри `$(...)` не считаются «уже переведённой строкой»: кириллица
  проверяется в тексте вне токенов.
- `request_many` получил собственный цикл повторов (3 попытки, `retry_after`/backoff ≤ 60 с),
  чтобы книги и дозапросы lang не дублировали retry-логику.

## Порядок работ

1. `token_re` + тест.
2. `books::scan` + счётчики + строка в UI.
3. `books::translate_selected` + промпт.
4. `append_entries` + вызов в `run_job_inner`.
5. Настройка + отчёт.
6. Тесты, `cargo test`, прогон на Apotheosis (133 страницы), проверка в игре.

Оценка: ~600 строк, 1–2 дня у исполнителя.
