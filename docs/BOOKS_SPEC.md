# Перевод книг Patchouli — спека для исполнителя

> [!NOTE]
> **Статус:** ✅ реализовано 24.12.2026, доработано 25.12.2026 (см.
> [«Изменения 25.12.2026»](#изменения-25122026)). Спайк подтверждён в игре 20.12.2026 (Apotheosis,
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
- В jar может уже лежать `ru_ru/<rel>.json` — он тоже читается и учитывается в готовности.
- `en_us/templates/...` — не страницы книги: не считаются и не переводятся.

## Что переводить

Белый список ключей на любой глубине JSON:

`name`, `description`, `title`, `text`, `extra_text`, `link_text`, `subtitle`, `landing_text`, `heading`

Всё остальное не трогать, в том числе `macros` (и ключи, и значения), `icon`, `flag`, `category`, `type`, `item`, `recipe`/`recipe2`, `entity`, `images`, `url`, `advancement`, `trigger`, `entries`, `multiblock`, `anchor`, `sortnum`, `x`, `y`, `priority`, `secret`, `turnin`, `book_texture`, `model`, `creative_tab`, `use_blocky_font`, `show_progress`, `use_resource_pack`, `i18n`, `*_color`.

Значение пропускается, если:

- пустое или `needs_translation() == false`;
- это плейсхолдер шаблона Patchouli: начинается с `#` и без пробелов (`#text`, `#heading`, `#footer`, `#flavor`, `#recipe`, `#output`, `#item1`…);
- без пробелов и содержит `:` или `.` — это id или lang-ключ (`book.apotheosis.name`, `patchouli:text`, `apotheosis:adventure`);
- уже содержит кириллицу (проверяется текст вне токенов `$(...)`).

Книги, которые хранят текст в lang-ключах (Ars Nouveau, Botania, Mystical Agriculture),
JSON-страницами не переводятся: значения-ключи (`guide.page.one`) пропускаются как литералы,
а переводятся сами lang-строки обычным lang-пайплайном; здесь же считается готовность
книги по покрытию ключей (`BookLangMap`). Ключи, которых нет в `en_us` мода, не учитываются.

## Токены

`src/text.rs::token_re()` сейчас **не** покрывает Patchouli-токены. Добавить альтернативу:

```
\$\([^)]{0,60}\)
```

Одна правка — работает и для lang (там `$(` почти не встречается, а если встречается, защита корректна). Проверить на:

`$(4)Deadly Module$()`, `$(p)`, `$(br2)`, `$(#3DB53D)`, `$(l:apotheosis:adventure/affix_loot)`, `$(кванты)`, `$(item.tipped)`.

`restore()` уже возвращает `None`, если модель потеряла маркер → Miss и повтор, как в lang. В `judge()` (translate.rs:844) добавить проверку для книг: число `\n` в переводе должно совпадать с исходником, иначе Miss.

## Сканирование

`src/scan.rs::scan_jar` после обхода lang-файлов вызывает
`books::scan(&mut archive, &ScanContext { pack_books, cache, lang })`, если `opts.books`
(настройка `books`, по умолчанию `true`). `pack_books` — `ru_ru`-страницы выбранного ресурспака
(`packsource::load_book_pages`, без `templates/`), `cache` — общий кэш строк, `lang` —
покрытие lang-ключей (`BookLangMap`: собирается в `scan_jar` по `existing`, `!needs_translation`,
библиотеке и кэшу).

Считаются все включённые книги (`use_resource_pack != false`), а не только непереведённые.
JSON не хранится, результат — `BookCounts` (переносится в `ModEntry` через `books::apply_counts`):

- `books` / `books_done` — книг всего / переведённых полностью (нет страниц к переводу,
  нет непокрытых lang-ключей, нет битых JSON) → `book_total` / `book_done`;
- `pages` — страниц с переводимыми литеральными строками; `pages_done` — покрытых `ru_ru`
  в jar/паке или кэшем; `pages_todo` — ещё не покрытых (→ `book_todo`);
  `pages_write` — требующих записи/обновления в ресурспаке (→ `book_pages_write`);
- `strings` — переводимых строк, `strings_todo` — без перевода → `book_strings` / `book_strings_todo`.

Пропуск:
- `templates/` — не страницы книги;
- `data/<ns>/patchouli_books/<book>/book.json` с `"use_resource_pack": false` — страницы такой
  книги лежат в `data/`, ресурспак их не перекроет;
- строки, уже покрытые `ru_ru` в jar/паке, кэшем или (для lang-ключей) `existing`/библиотекой/кэшем,
  в «к переводу» не попадают, но остаются в общих `strings`.

Частично переведённая страница: если страницы нет в паке и в jar-`ru_ru` не все строки —
её нужно дописать; если страница в паке уже есть и неполна — её нужно переписать
(страница в паке перекрывает jar целиком, даже полный jar-`ru_ru`).

## Перевод

Новый модуль `src/books.rs`:

1. `pub fn translate_selected(...)` — для каждого выбранного мода с `has_book_work()`
   (`book_todo > 0 || book_pages_write > 0`) заново открыть jar (полный путь хранится в
   `ModEntry.source_path`), читать страницы по одной, `serde_json::Value`, обойти, перевести
   строки из белого списка, записать обратно `to_string_pretty` + `\n`, вернуть файлы для пака
   (`Result<Option<BookTranslation>>`, `None` — отмена).
2. Переиспользовать `translate.rs::request_many` и `judge` — сделать их `pub(crate)`, не копировать retry-логику.
3. Батчи: `settings.batch_size` строк и бюджет `batch_char_budget(batch_size)` (210 символов
   на строку, минимум 4200); строки, уже взятые из jar/пака/кэша, в запрос не попадают.
   Результаты кладутся в общий кэш.
4. Промпт: `build_prompt` + два правила для книг: (а) сохраняй маркеры `[[n]]`; (б) перевод не длиннее оригинала — текст страницы Patchouli при переполнении обрезается.
5. Кэш общий с lang: ключ — исходная строка; кэш-хит принимается только при совпадении числа `\n`.
6. Отмена и лог — как в lang-цикле (`cancel.load`, `Event::Log`).
7. Ошибочные строки батча (`Err(Miss)`) повторяются по одной до `BOOK_RETRY_ATTEMPTS = 2` раз
   (`translate_one`) с подсказкой под причину (`retry_hint`: обрыв, `\n`, маркеры, английский
   текст, пропуск в ответе, пустой ответ). Батч целиком `Absent` в индивидуальные повторы не
   идёт — все его строки сразу считаются пропущенными. Оставшиеся без перевода строки попадают
   в `BookTranslation.misses` (`mod_name`, `page`, `source`, `reason`) и в журнал
   («без перевода N»).

## Запись пака

`src/pack.rs`: новая функция

```rust
pub fn append_entries(path: &Path, files: &[(String, Vec<u8>)]) -> Result<PathBuf>
```

Копирует zip как `update_resource_pack` (tmp + rename + .bak), заменяет/добавляет переданные пути, `pack.mcmeta` не трогает.

Вызов в `translate.rs::run_job_inner` после записи lang-пака, только если `files` не пуст. Учесть обе ветки: `update_resource_pack` (существующий пак) и `write_resource_pack` (новый).

`BookTranslation.files` — только реально изменённые страницы; `pages` и `strings` — сколько
страниц и строк изменено (записано/обновлено в паке). Страница, которая уже полностью совпадает
с паком, не переписывается и не считается.

## Настройки и отчёт

- `settings.rs`: `pub books: bool`, default `true`, `#[serde(default = "default_true")]`; чекбокс «Переводить книги Patchouli». Выключен — `books::scan` не вызывается.
- `Outcome` + `report.json`: `book_pages`, `book_strings`, `book_misses` (`[{mod_name, page, source, reason}]`);
  отчёт пишется, если есть `entries`, `book_misses`, `book_pages` или `book_strings`.
- UI: колонка **«Книги»** (`book_done/book_total`, ✓ зелёным при готовности; тултип «переведено X из Y ·
  осталось Z · страниц …»; сортировка `SortKey::BooksDone` по остатку книг, затем по `book_total`) и
  колонка **«Стр. книг»** (`SortKey::Books`: страницы с литеральными строками, тултип
  «готово / к переводу / записать в пак»). В футере: сводка «книг X/Y · страниц …», кнопка
  «Записать N стр. книг в ресурспак» (когда переводить нечего, но страницы не записаны) или
  «Перевести … и записать N стр. книг в ресурспак». Фильтр «Только непереведённые» учитывает
  `needs_work()` и `book_done < book_total`; статус мода зелёный только когда готовы и lang,
  и все книги, и `book_pages_write == 0`.
- CLI `--scan` / `--run` / `--dry-run`: «книги: X/Y, страниц: N (готово …, к переводу …),
  строк: M (к переводу …), записать в пак: K стр.»; `--dry-run` через `books_summary`.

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
      служебных поддеревьев, общий кэш с lang, батчи по `batch_size` и
      `batch_char_budget(batch_size)`, отмена,
      логи, `judge(book = true)` с проверкой числа `\n` (`Miss::LineBreaks` — «сбиты переводы строк»).
- [x] `pack::append_entries` + `write_pack_skeleton` (пак только с `pack.mcmeta` для книг без lang),
      вызов после сборки/дописывания lang-пака.
- [x] `settings.books` (по умолчанию `true`), чекбокс «Переводить книги Patchouli» с пересканом,
      `Outcome` и `report.json` (`book_pages`, `book_strings`), CLI `--scan`/`--run`/`--dry-run`.
- [x] Тесты: `whitelist_changes_only_text_fields`, `ids_and_lang_keys_are_not_queued`,
      `cyrillic_inside_macro_token_does_not_skip_english_prose`, `macros_subtree_is_untouched`,
      `page_paths_are_validated_and_templates_are_skipped`, `fake_jar_is_scanned_and_packed`,
      `cache_hit_skips_model_call`, `judge_book_rejects_changed_line_breaks`,
      `books_only_jar_is_scanned_only_when_books_enabled`, `append_entries_preserves_replaces_and_adds`,
      `books_flag_is_read_from_config`. Всего **82/82** теста на 24.12.2026
      (после доработки 25.12.2026 — **93/93**, см. ниже).
- [ ] Прогон на Apotheosis (133 страницы) и проверка книги в игре — после сборки тестовой сборки.

Отличия от плана (в пользу надёжности):

- Книги переоткрываются по `ModEntry.source_path`, а не по `file_name`.
- Кэш-хит для книги принимается только при совпадении числа `\n` с исходником.
- Русские имена макросов внутри `$(...)` не считаются «уже переведённой строкой»: кириллица
  проверяется в тексте вне токенов.
- `request_many` получил собственный цикл повторов (3 попытки, `retry_after`/backoff ≤ 60 с),
  чтобы книги и дозапросы lang не дублировали retry-логику.

## Изменения 25.12.2026

Причина: на живом паке и сборке из 8 книг с Patchouli многие страницы не переводились или
не считались, а столбец «Книги» показывал только страницы (и включал шаблоны).

- [x] **Скан считает все книги и страницы**, а не только непереведённые: готовый `ru_ru` в jar
      и в выбранном паке (`packsource::load_book_pages`, без `templates/`), кэш строк, покрытие
      lang-ключей (`BookLangMap` в `scan_jar`: `existing`, `!needs_translation`, библиотека, кэш).
      `BookCounts` → `ModEntry`: `book_total`, `book_done`, `book_pages`, `book_pages_done`,
      `book_todo`, `book_pages_write`, `book_strings`, `book_strings_todo`. `templates/`
      (и `assets/.../en_us/templates/**`) и книги с `use_resource_pack: false` исключены.
- [x] **`heading` добавлен в белый список**; `#`-плейсхолдеры без пробелов (`#text`, `#heading`,
      `#footer`, `#flavor`, `#recipe`, `#output`, `#itemN`) пропускаются; `#Level` в `text.rs`
      (цветовой токен) не трогается.
- [x] **Повторы строк книг**: `Err(Miss)` из батча повторяется по одной до `BOOK_RETRY_ATTEMPTS = 2`
      раз с подсказкой `retry_hint` по причине (`Truncated`, `LineBreaks`, `Broken`, `Untranslated`,
      `Absent`, `Empty`); оставшиеся строки → `BookTranslation.misses` → `book_misses` в
      `report.json` и в логах («без перевода N»). Батч целиком `Absent` в индивидуальные повторы
      не идёт.
- [x] **Книги с lang-ключами (i18n)** считаются переведёнными по покрытию ключей в `en_us`
      (`BookLangMap`), а не по страницам: ключи без пробелов с `.`/`:` не переводятся как литералы,
      но входят в готовность книги; ключи, которых нет в `en_us`, не учитываются.
- [x] **Колонка «Книги»** (`SortKey::BooksDone`) — книг переведено/всего (`done/total`, ✓ зелёным
      при готовности, тултип «переведено X из Y · осталось Z · страниц …»), сортировка по
      `books_todo()`, затем по `book_total`; старая колонка страниц переименована в «Стр. книг»
      (`SortKey::Books`). Сводка в футере, кнопка «Записать N стр. книг в ресурспак», фильтр
      «Только непереведённые» (`needs_work() || book_done < book_total`) и цвет статуса
      (`book_done == book_total && book_pages_write == 0`) учитывают книги и недописанные страницы.
- [x] **Частично переведённые страницы**: если страница в паке есть и неполна, она дополняется
      и перезаписывается (перекрывает jar целиком); страница с полным jar-`ru_ru` в пак не пишется,
      пока её там нет; страница, покрытая только кэшем, пишется в пак.
- [x] **Тесты +11** (итого **93/93**): `heading_is_translated_and_template_placeholders_are_skipped`,
      `page_paths_are_validated_and_templates_are_skipped`,
      `extract_page_translations_rejects_broken_values`, `i18n_book_done_uses_lang_key_coverage`,
      `i18n_book_done_is_counted_through_full_scan`,
      `failed_strings_are_retried_individually_with_hint`,
      `unrecoverable_book_string_is_reported_in_misses`,
      `partially_translated_jar_page_is_completed_in_pack`, `cache_hit_skips_model_call`,
      `pack_pages_are_counted_and_merged_with_model`,
      `reads_book_pages_from_pack_and_skips_templates`,
      `books_summary_and_work_flags_count_selected_only`,
      `sort_by_books_done_puts_unfinished_first`; обновлены ожидания `fake_jar_is_scanned_and_packed`.
- [ ] Живой прогон с моделью и проверка в игре: локальный `llama-server` (127.0.0.1:8080) в сессии
      25.12 был недоступен; проверено на изолированной копии пака без сети (`--scan`, `--dry-run`).

## Порядок работ

1. `token_re` + тест.
2. `books::scan` + счётчики + строка в UI.
3. `books::translate_selected` + промпт.
4. `append_entries` + вызов в `run_job_inner`.
5. Настройка + отчёт.
6. Тесты, `cargo test`, прогон на Apotheosis (133 страницы), проверка в игре.

Оценка: ~600 строк, 1–2 дня у исполнителя.
