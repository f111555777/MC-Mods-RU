# Архитектура MC Mods RU

Документ описывает, из чего состоит приложение, как проходит строка от `.jar` до ресурспака
и где что хранится. Актуально на 29.12.2026 (**121 тест**, схема библиотеки v1,
`PROMPT_VERSION = "v2"`, книги Patchouli и квесты FTB Quests встроены в общий пайплайн).

## 1. Общая картина

```mermaid
flowchart TD
    subgraph UI["app.rs — egui"]
        FP["Панель настроек<br/>папки · провайдер · модель · пак · библиотека"]
        MT["Таблица модов"]
        ST["Живой статус<br/>фаза · батч · скорость · счётчики"]
        LOG["Журнал + фильтры + тосты"]
    end

    subgraph CORE["Пайплайн"]
        SCAN["scan.rs<br/>обход mods и разбор .jar<br/>+ запись FTB Quests"]
        BOOKS["books.rs<br/>книги Patchouli<br/>en_us → ru_ru"]
        QUESTS["quests.rs + snbt.rs<br/>квесты FTB Quests<br/>modern lang / legacy главы"]
        LANG["lang.rs<br/>JSON / .lang / BOM / cp1251"]
        SRC["packsource.rs<br/>чтение ru_ru из zip"]
        TR["translate.rs<br/>очередь · батчи · повторы · дозапрос"]
        TXT["text.rs<br/>токены · цвета · эвристики"]
        PR["providers.rs<br/>llama.cpp / OpenAI API"]
        LIB["library.rs<br/>SQLite translation memory"]
        PACK["pack.rs<br/>запись ru_ru.zip"]
        GAME["game.rs<br/>версия · pack_format · options.txt"]
    end

    FP --> SCAN
    MT --> TR
    SCAN --> LANG
    SCAN --> BOOKS
    SCAN --> QUESTS
    SCAN --> SRC
    SCAN --> LIB
    SCAN -->|"ScanReport: ModEntry + строки"| TR
    TR --> TXT
    TR --> PR
    TR --> LIB
    TR --> BOOKS
    TR --> QUESTS
    QUESTS -->|"файлы квестов на месте"| FS["config/ftbquests/quests<br/>+ .mcmod-ru.bak"]
    BOOKS --> PACK
    TR --> PACK
    TR --> GAME
    TR --> ST
    TR --> LOG
    PACK --> FP
```

Приложение — один процесс Rust (eframe/egui 0.38, edition 2024). В `main.rs` выбирается режим:
CLI-команда (`--scan`, `--run`, `--library-*`, `--help`) или графический интерфейс.
Рабочий поток перевода общается с UI через канал `std::sync::mpsc` событиями
`translate::Event` (`Log`, `Progress`, `Done`, `Failed`, `Cancelled`, `Models`, `ScanDoneGeneration`).

## 2. Модули

| Файл | Строк | Ответственность |
|---|---:|---|
| `src/main.rs` | ~400 | Разбор аргументов CLI (`--scan`, `--run`, `--dry-run`, `--pack`, `--instance`, `--library-*`), печать отчётов (включая сводку квестов), запуск eframe (`MC Mods RU`, 1120×760). |
| `src/app.rs` | ~2520 | Всё окно egui: тема и шрифты, панель настроек, таблица модов (столбцы «Книги», «Стр. книг», «Квесты»), живой статус (в т. ч. `Phase::Quests` и отдельная полоса квестов), спарклайн, журнал, тосты, диалоги выбора папок. |
| `src/model.rs` | ~550 | `ModEntry` (счётчики книг `book_*` и квестов `is_quests`/`quest_legacy`/`quest_keys`/`quest_keys_done`/`quest_strings`/`quest_strings_todo`/`quest_keys_write`, `has_quest_work()`, `display_strings()`/`display_todo()`), `NamespaceLangs`, `ScanReport`, `LogLevel`, `LogLine`, `Phase` (+ `Quests`), `Progress`, сводки `lang_summary`/`books_summary`/`quests_summary`. |
| `src/settings.rs` | ~360 | `Settings` и `ProviderKind`, значения по умолчанию (`books = true`, `quests = true`), загрузка/сохранение `config.json`, `MCMOD_RU_HOME`, `config_dir`/`data_dir`, `quests_dir()` (`<instance_root>/config/ftbquests/quests` или рядом с `mods_dir`), `openai_url_error()` — проверка URL OpenAI (только `https://`, кроме локальных `127.0.0.1`/`localhost`/`[::1]`), `Settings` намеренно без `Debug` (внутри `openai_key`). |
| `src/scan.rs` | ~600 | Рекурсивный обход `mods`, чтение метаданных (`fabric.mod.json`, `mods.toml`, `mcmod.info`), извлечение `en_us`/`ru_ru` из jar, сборка `BookLangMap` (покрытие lang-ключей), вызов `books::scan`, слияние с готовым паком, подсчёт `todo`/библиотеки/кэша; в конце — `quests::scan` и синтетическая запись `FTB Quests` (даже если `.jar` нет). |
| `src/books.rs` | ~1760 | Книги Patchouli: пути `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json` → `ru_ru`, без `templates/`, пропуск книг с `use_resource_pack: false`, белый список ключей (включая `heading`, без `macros` и служебных поддеревьев), `scan` → `BookCounts` (готовность по `ru_ru` в jar/паке, кэшу, lang-ключам), `apply_counts`, `collect_sources`, `translate_selected`/`translate_with` (кэш, батчи, повторы по одной с подсказкой, отмена, лог), `BookTranslation { files, pages, strings, misses }`. |
| `src/quests.rs` | ~1730 | Квесты FTB Quests: `detect_mode` (`Modern` — `lang/en_us*`, `Legacy` — `chapters/`), `scan` → `QuestCounts`/`QuestScan`, `make_entry` (синтетический `ModEntry`), `collect_sources` (защита кэша от чистки), `translate_dir`/`translate_dir_with`: modern — чтение `en_us`/`ru_ru` (корень + split), перевод, консолидированный `lang/ru_ru.snbt` и починка испорченных split-файлов; legacy — обход SNBT-полей, перевод по спанам с конца файла, `<файл>.mcmod-ru.bak`; `QuestTranslation { mode, keys, strings, misses }`, `QuestMissEntry`. |
| `src/snbt.rs` | ~640 | SNBT-парсер/сериализатор: узлы со спанами байтов (`Node.start`/`end`), `Snbt::{Compound, List, String, Int, …}`, `Node::as_text()`, `snbt::quote` (кавычки и экранирование), `write_key`; используется квестами для чтения `lang/*.snbt` и точечной замены строковых литералов в legacy-главах. |
| `src/lang.rs` | ~180 | Разбор/сериализация JSON-локализаций (плоские и вложенные ключи), legacy `.lang`, BOM, декодирование cp1251, имена файлов `ru_ru.json` / `ru_RU.lang`. |
| `src/packsource.rs` | ~215 | `load(&Path)` — чтение `assets/<ns>/lang/ru_ru.*` из выбранного zip; `load_book_pages(&Path)` — `assets/<ns>/patchouli_books/<book>/ru_ru/**/*.json` (без `templates/`, лимит 64 МиБ на запись). |
| `src/text.rs` | ~710 | Защита жёстких токенов маркерами `[[n]]` (включая Patchouli `$(...)`, значения `{...}` и literal `\n`), удаление/восстановление цветов `§x` и `&x`, проверка баланса токенов, артефакты `%`, эвристики обрыва и `needs_translation`. |
| `src/providers.rs` | ~500 | HTTP-клиент `ureq`: llama.cpp (`/v1/chat/completions`, `/v1/models`) и OpenAI-совместимый (`/chat/completions`, `/models`), structured output, разбор ответа, валидация переводов (`validate_translation`: бренд-исключение только для аббревиатур из одних заглавных букв в исходнике без токенов/цветовых кодов), повторы на уровне ошибок API; проверка HTTPS для OpenAI перед каждым запросом и маскировка ключа в тексте ошибок (`[redacted]`). |
| `src/translate.rs` | ~1990 | Оркестрация прогона: очередь, батчи, кэш `translations.json`, lookup в библиотеке, запросы, `PromptKind::{Plain, Book, Quest}` (`build_prompt_kind`/`request_many_ex`/`judge_kind`), `judge` (включая книжную проверку `\n` и `Miss::LineBreaks`), дозапросы, `Retain`, этап книг, этап квестов (`quests::translate_dir`), запись пака (`write_pack_skeleton`/`append_entries`), отчёт о пропусках (`entries`/`book_misses`/`quest_misses`), `Outcome` (в т. ч. `quest_keys`/`quest_strings`/`quest_misses`), события для UI. |
| `src/library.rs` | ~1450 | SQLite-библиотека переводов (WAL): схема v1, `lookup_valid`, `put_global_batch`/`put_mod_batch`, harvest, импорт/экспорт JSONL, миграция старого кэша, статистика, `vacuum`. |
| `src/pack.rs` | ~690 | `write_resource_pack` / `write_pack_skeleton` (новый zip), `update_resource_pack` (дописать lang в готовый), `append_entries` (добавить/заменить файлы книг в существующем zip), `pack.mcmeta`, санитизация имени, `.tmp` + `.bak`. |
| `src/game.rs` | ~375 | Определение корня сборки и версии Minecraft, таблица `PACK_FORMATS`, `pack_format_for`, включение пака в `options.txt` (атомарно, с бэкапом). |
| `scripts/clean_corrupted.mjs` | ~520 | Node.js 22+ скрипт чистки испорченных записей в `library.db` и `translations.json`. |

Тесты (`#[cfg(test)]`) распределены по модулям; всего **121 тест** (`cargo test`).

## 3. Путь одной строки

1. **Скан (`scan.rs`)**
   - обход `mods_dir` (рекурсивно, с ограничением глубины), для каждого `.jar` читается
     метаинформация (лимит 1 МиБ на метаданные);
   - `en_us.json`/`en_us.lang` (лимит 16 МиБ) → `Vec<(key, source)>`;
   - `ru_ru` из мода и выбранного пакета (`packsource.rs`) → `existing`;
   - строка попадает в `todo`, если `needs_translation(source)` и её нет в существующих
     переводах (с учётом `reuse_existing`, `skip_non_latin`, библиотеки и кэша).
2. **Очередь (`translate.rs`)**
   - строки дедуплицируются, проверяются по библиотеке (`resolve_translation`) и кэшу;
   - строки с попаданием в библиотеку/кэш сразу считаются готовыми (`library_hits`, `cache_hits`);
   - остальные разбиваются на батчи: не больше `batch_size` строк и не больше
     `batch_char_budget(batch_size)` символов (210 на строку, минимум 4200)
     на запрос (`make_batches`).
3. **Запрос (`providers.rs`)**
   - `build_prompt` отправляет JSON-объект `{"0": "строка", ...}` с инструкцией перевести
     значения на русский и сохранить ключи;
   - `response_schema` формирует строгое JSON-схему: свойства `"0".."N-1"`, все в `required`,
     `additionalProperties: false`;
   - для llama.cpp: `response_format` как json_schema + `chat_template_kwargs.enable_thinking = false`,
     температура из настроек; таймауты: connect 20 с, запрос 300 с;
   - для OpenAI-совместимого: тот же чат без схемы (обычный JSON), ключ в `Authorization`;
     перед запросом повторно проверяется HTTPS (`openai_url_error`), а ключ в тексте ошибок
     провайдера заменяется на `[redacted]`.
4. **Проверка (`judge` в `translate.rs` + `text.rs`)**
   - токены исходника заменяются маркерами `[[0]]`, `[[1]]`… (у каждого вхождения свой маркер);
   - ответ модели: `restore` возвращает токены; лишние маркеры при наличии токенов → `Broken`,
     выдуманные маркеры без токенов в исходнике просто удаляются;
   - `restore_formatting` переносит ведущие цвета и хвостовой сброс каждой строки из исходника;
   - `tokens_balanced` — число вхождений каждого токена должно совпадать с исходником;
   - `validate_translation` — перевод должен быть русским (кириллица), кроме исходников без
     латиницы и брендов/аббревиатур, оставленных как есть;
   - `has_token_artifacts` — ловит мусор вида `%CУрон`, `50% c% шанс`, `% o`;
   - `looks_truncated` — потерянные цифры, висячий предлог/союз, хвостовой пробел и т. п.;
   - классификация промахов: `Absent`, `Broken`, `Empty`, `Untranslated`, `Truncated`,
     `LineBreaks` (для книг — число `\n` не совпало с исходником, подпись «сбиты переводы строк»).
5. **Повторы и дозапросы**
   - до 3 попыток на батч (повтор при фатальных 4xx не делается, 429/5xx — да;
     задержка `retry_after` или экспоненциальная `2^attempt` с);
   - для `Untranslated`-строк: один запрос на все с подсказкой «переведи, это не бренд»;
     если снова латиница — запись `Origin::Retain` (target = source) в библиотеку/кэш;
   - остальные промахи дозапрашиваются одним запросом, затем битые/пустые — по одной строке;
   - итог по батчу пишется в журнал: `Батч i/N · X/Y строк · T с` (+ `· дозапрос +K`).
6. **Сохранение**
   - переводы пишутся в кэш (`Cache::put`) и в библиотеку батчами (с `model`, `prompt_version`);
   - перед сборкой вызывается `cache.prune_dead_keys` и flush библиотеки;
   - `pack.rs` собирает zip и атомарно заменяет целевой файл;
   - если были пропуски — рядом с паком пишется `<stem>.translation-report.json` с причинами
     (`Absent`/`Broken`/`Truncated`/`Empty`/`Untranslated` → русские подписи);
   - в конце — `VACUUM` библиотеки и итоговая статистика в лог.

### Книги Patchouli (`books.rs`)

- **Скан (`books::scan`)** вызывается из `scan_jar`, если `ScanOptions.books` (настройка
  `settings.books`), после lang-цикла — чтобы для книг с текстом в lang-ключах уже было
  известно покрытие ключей. Ищет `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json`;
  путь валидируется (без `..`, `\`, `:`, только `.json`), `templates/` — не страницы книги.
  Книги с `"use_resource_pack": false` в `data/<ns>/patchouli_books/<book>/book.json`
  исключаются. Считаются **все** включённые книги и страницы, а не только непереведённые:
    - `pages` — страницы с переводимыми литеральными строками; `pages_done` — покрытые
      `ru_ru` в jar или в выбранном паке (`packsource::load_book_pages`) либо общим кэшем;
      `pages_todo` — ещё не покрытые; `pages_write` — требующие записи/обновления в паке
      (страницы нет в паке и не все строки в jar-`ru_ru`, либо страница в паке есть, но неполна);
    - `strings` — переводимые литеральные строки, `strings_todo` — без перевода;
    - `books_done` — книги без `pages_todo`, без непокрытых lang-ключей и без битых JSON.
  `BookCounts` → `ModEntry` через `books::apply_counts` (`book_total`, `book_done`,
  `book_pages`, `book_pages_done`, `book_todo`, `book_pages_write`, `book_strings`,
  `book_strings_todo`). Моды только с книгами попадают в список (ошибка битого lang-файла
  снимается).
- **Lang-ключи (i18n)**: `scan_jar` собирает `BookLangMap` (для каждого namespace —
  `en_us`-ключи и `covered`: `existing`, `!needs_translation`, попадание в библиотеку/кэш).
  Ключи без пробелов с `.`/`:` в тексте страницы не переводятся как литералы
  (`looks_like_lang_key`), но учитываются в готовности книги: ключ, которого нет в `en_us`,
  не учитывается; покрытые — не мешают `books_done`.
- **Белый список строк**: `name`, `description`, `title`, `text`, `extra_text`, `link_text`,
  `subtitle`, `landing_text`, `heading` на любой глубине. Поддеревья `macros`, `icon`, `flag`,
  `category`, `type`, `item`, `recipe*`, `entity`, `images`, `url`, `advancement`, `trigger`,
  `entries`, `multiblock`, `anchor`, `sortnum`, `x`, `y`, `priority`, `secret`, `turnin`,
  `book_texture`, `model`, `creative_tab`, `use_blocky_font`, `show_progress`,
  `use_resource_pack`, `i18n` и ключи `*_color` не обходятся вовсе. Пропускаются пустые
  строки, `needs_translation() == false`, плейсхолдеры шаблонов (`#text`, `#heading`,
  `#footer`, `#flavor`, `#recipe`, `#output`, `#itemN` — начинаются с `#` и без пробелов),
  строки без пробелов с `:` или `.` (id/lang-ключи) и строки, где кириллица есть вне токенов.
- **Перевод (`books::translate_selected` → `translate_with`)**: заново открывает jar по
  `ModEntry.source_path`, читает страницу (лимит 8 МиБ), берёт уникальные строки. Сначала
  берёт готовое из jar-`ru_ru` и пак-`ru_ru` (пак поверх jar), затем из общего с lang кэша
  (кэш-хит принимается только при совпадении числа `\n`), остальное режет на батчи
  (`settings.batch_size`, бюджет `batch_char_budget(batch_size)`) и зовёт
  `request_many(..., book = true)` — промпт с правилами про маркеры `[[n]]` и «не длиннее
  оригинала», `judge` дополнительно требует совпадения числа `\n`.
  `Err(Miss)` из батча повторяется по одной строке до `BOOK_RETRY_ATTEMPTS = 2` раз с
  подсказкой `retry_hint` под причину (`Truncated`, `LineBreaks`, `Broken`, `Untranslated`,
  `Absent`, `Empty`); батч целиком `Absent` в повторы не идёт. Успешные переводы кладутся в
  кэш; оставшиеся без перевода строки логируются и попадают в `BookTranslation.misses`.
- **Запись**: изменённые страницы сериализуются `to_vec_pretty` + `\n` в
  `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>.json`; путь в паке — зеркальный.
  `BookTranslation.files` — только реально изменённые страницы, `pages`/`strings` — сколько
  страниц и строк изменено (записано/обновлено в паке). `books::collect_sources` возвращает
  исходные строки книг, чтобы `prune_dead_keys` не удалил их из общего кэша.
- **Пак**: если lang-строк нет (например, только книги или только квесты), создаётся
  `write_pack_skeleton` (zip с одним `pack.mcmeta`). В режиме `existing_pack` lang-файлы и
  книги пишутся в тот же готовый пак, если «Имя пака» совпадает с именем выбранного zip;
  при другом имени создаётся новый zip в папке вывода на основе готового
  (`write_resource_pack_from`/`copy_resource_pack`), исходный файл не меняется. Затем `pack::append_entries` добавляет/заменяет страницы,
  сохраняя остальные записи и `pack.mcmeta`, через `.tmp` + rename (`.bak` — если его ещё нет).
- **Отчёт и итоги**: `Outcome.book_pages` (изменённые/записанные страницы),
  `Outcome.book_strings` (переведённые строки), `Outcome.book_misses` (число строк без
  перевода); в `translation-report.json` — `book_pages`, `book_strings`, `book_misses`
  (`[{mod_name, page, source, reason}]`). Исходные строки книг не пишутся в `library.db` —
  только в общий кэш переводов.

### Квесты FTB Quests (`quests.rs`, `snbt.rs`)

- **Где искать**: `Settings::quests_dir()` — `<instance_root>/config/ftbquests/quests`, если
  `instance_root` задан, иначе `config/ftbquests/quests` рядом с `mods_dir` (или в `mods_dir`,
  если он уже указывает на корень сборки). Настройка `settings.quests` (по умолчанию `true`).
- **Синтетическая запись**: `scan::scan` в конце (после обхода jar, даже если `.jar` нет)
  вызывает `quests::scan` и `quests::make_entry`: `ModEntry` с `is_quests = true`,
  `file_name = name = "FTB Quests"`, `mod_id = "ftbquests"`, `source_path = quests_dir` и
  счётчиками `quest_*`. В `library.db` и ресурспак квесты не пишутся; переводы — в общем
  JSON-кэше (`prune_dead_keys` учитывает `quests::collect_sources`). Строки источника идут
  через `scan`/`scan_jar`-независимый путь: если lang/книг нет, а квесты записаны —
  создаётся ресурспак-каркас (`write_pack_skeleton`).
- **Определение формата (`detect_mode`)**: `Modern`, если в `lang/` есть `en_us.snbt` или
  `en_us/**/*.snbt`; `Legacy`, если есть `chapters/**/*.snbt` или `chapter_groups.snbt`;
  иначе `None` (предупреждение в журнал).
- **Modern (FTB Quests 1.21+, Lang Splitter)**:
  - читаются `lang/en_us.snbt` и `lang/en_us/**/*.snbt` (split-файлы перекрывают корень);
    ключи фильтруются `is_translation_key`: `<kind>.<HEX-ID>.<title|quest_subtitle|quest_desc|chapter_subtitle>`;
    значения — строки или плоские списки строк (`QuestText::Single`/`List`);
  - `effective_ru` повторяет порядок загрузки Lang Splitter: split-файлы `lang/ru_ru/...`
    приоритетнее корневого `lang/ru_ru.snbt`;
  - строки к переводу: `quest_needs_translation` (пропускает пустые, без латиницы, с
    кириллицей вне токенов, значения-ключи `{...}`, id/пути без пробелов с `:`/`/`/`\`);
    готовность — `quest_translation_valid` (непустой, то же число `\n`, `translation_valid`),
    иначе попадание в кэш;
  - запись: консолидированный `lang/ru_ru.snbt` (все ключи из `en_us`, у которых есть
    русский текст; для списка — хотя бы один переведённый элемент) + исправление испорченных
    значений в существующих split-файлах `lang/ru_ru/...` (чтобы Lang Splitter не перекрыл
    перевод старым английским); файл пишется через `.tmp` + rename, перед первой правкой —
    `<имя>.mcmod-ru.bak`; если содержимое не изменилось, файл не трогается.
- **Legacy (FTB Quests 1.20.1)**:
  - файлы: `data.snbt`, `chapter_groups.snbt`, `chapters/*.snbt`, `reward_tables/*.snbt`;
  - обход дерева `snbt::parse`: текстовые поля `title`, `subtitle`, `description`,
    `chapter_subtitle`, `lock_message`, `hover` (строка или список строк) — остальное
    пропускается; поддеревья `item`, `icon`, `tag`, `nbt`, `id` не обходятся вовсе;
  - оригинал для повторного скана — `<файл>.mcmod-ru.bak` (создаётся один раз перед первой
    правкой; источник английских `source_items`), поэтому после патча счётчики остаются
    полными (`keys = 4/4`, `strings_todo = 0`), а не схлопываются до нуля;
  - запись: точечная замена строковых литералов по байтовым спанам `Node.start..Node.end`
    (`snbt::quote`), замены применяются с конца файла, чтобы не сбить смещения; файл
    переписывается только при изменениях (`.tmp` + rename), в журнал — строка на файл с
    именем резервной копии.
- **Перевод**: `translate_dir` → `translate_dir_with` (тестируемая версия с подменяемым
  `BatchTranslate`); уникальные строки собираются из `effective_ru`/текущих значений, кэша
  и `en_us`, затем `translate_pending`: батчи `make_batches(batch_size, batch_char_budget(batch_size))`,
  `request_many_ex(..., PromptKind::Quest, tx)` (промпт требует сохранять `[[n]]`, `&x`-коды
  и `\n`, не переводить id/ключи), повтор по одной строке при `Err(Miss)`, кэш
  `cache.put`. Неудачные строки → журнал (`Квесты: строка без перевода (…)`) и
  `QuestMissEntry { key, source, reason }`; ключ для legacy — `<файл>#<field_id>`.
- **Итоги**: `QuestTranslation { mode, keys, strings, misses }`; `Outcome.quest_keys` —
  реально записанные/обновлённые ключи (совпавшие с уже валидным переводом не считаются),
  `quest_strings` — записанные строки, `quest_misses` — число пропусков. В
  `*.translation-report.json` — `quest_keys`, `quest_strings`, `quest_misses`; квесты
  считаются сделанными (`quest_done`), только если записаны ключи или есть пропуски.

## 4. Хранение данных

`config_dir()` = `%APPDATA%\mcmod-ru`, если не задана переменная `MCMOD_RU_HOME`
(она полностью заменяет каталог данных — удобно для изолированных проверок).

| Файл | Формат | Примечания |
|---|---|---|
| `config.json` | JSON `Settings` | tmp+rename, бэкап `config.json.bak`; BOM снимается; битый конфиг → копия `.json.bad` и значения по умолчанию. Старые поля (`Ollama`, `ollama_url`, `ollama_model`, `glossary_path`, `install_to_game`) читаются/игнорируются. |
| `cache/translations.json` | `{ metadata: {model, prompt_version, salt}, entries: { "<sha256(salt+0+text)>": "перевод" } }` | Лимит чтения 64 МиБ; соль = `"<model>\|<PROMPT_VERSION>\|"`; при несовпадении соли кэш очищается; повреждённый файл → `translations.json.bad`; мёртвые ключи удаляются. Общий для lang, страниц книг Patchouli и квестов FTB Quests. |
| `library/library.db` | SQLite, WAL, `user_version = 1` | Таблицы `global_entries` и `mod_entries`; см. ниже. Переводы книг и квестов сюда не пишутся. |
| `progress/progress.json` | JSON `Progress` | Рантайм-поля (`phase`, счётчики, батчи) помечены `#[serde(skip)]` и в файл не пишутся. |
| `<pack>.zip` | zip | `pack.mcmeta` (`pack_format`, `description`), `assets/<ns>/lang/ru_ru.json` (1.13+) или `ru_RU.lang` (1.12), `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>.json`. |
| `<pack>.translation-report.json` | JSON | Создаётся при пропусках или переведённых/записанных книгах или квестах: `{pack, book_pages, book_strings, entries: [{namespace, key, mod_name, source, reason}], book_misses: [{mod_name, page, source, reason}], quest_keys, quest_strings, quest_misses: [{key, source, reason}]}`. |
| `config/ftbquests/quests/lang/ru_ru.snbt` | SNBT | Modern-квесты (1.21+): консолидированный перевод; переводы пишутся в файлы сборки, не в ресурспак. |
| `<файл квестов>.mcmod-ru.bak` | SNBT | Legacy-квесты (1.20.1): оригинал главы/таблицы до первой правки; источник английских строк для повторного скана. Рядом с изменённым `lang/ru_ru.snbt` или split-файлом modern тоже создаётся `.mcmod-ru.bak`. |

### Схема `library.db` (v1)

- `global_entries`: `source_hash`, `source_lang`, `target_lang`, `source_text`, `target_text`,
  `origin`, `trust_rank`, `reviewed`, `model`, `prompt_version`, `glossary_hash` (оставлен для
  совместимости; глоссарий удалён), `created_at`, `updated_at`, `last_used_at`, `use_count`.
  Уникальный индекс `(source_lang, target_lang, source_hash)`.
- `mod_entries`: то же + `mod_id`, `mod_name`, `namespace`, `item_key`.
  Уникальный индекс `(mod_id, namespace, item_key, source_lang, target_lang, source_hash)`.
- `Origin` и доверие: `Manual` (4, reviewed), `Retain` (3, reviewed), `Mod`/`Pack` (2),
  `Model`/`Import` (1). `lookup_valid` пишет `use_count + 1`, `last_used_at`.
- UPSERT: замена при `excluded.trust_rank > trust_rank` **или** при равном ранге и
  изменившемся `model`/`prompt_version` (чтобы смена модели обновляла машинные записи,
  но повтор того же прогона ничего не менял).
- Миграция старого кэша: ключ `SHA256(model_salt + "\0" + source)` из `translations.json`
  пересчитывается под текущие модель/промпт; импортируются только точные совпадения,
  после попытки флаг `library_migrate_legacy` снимается.

## 5. Токены и правила текста (`text.rs`)

- **Жёсткие токены** (заменяются маркерами `[[n]]`):
  `%COST%`-подобные `%[A-Z][A-Z0-9_]*%`, printf/Java-форматы
  `%(?:\d+\$)?[-+#0',(]*\d*(?:\.\d+)?[sSdoxXeEfgGaA%]` (без пробела в флагах, чтобы
  «25% chance» не считалось спецификатором), `${...}`, `{{...}}`, `{player}`,
  `&#RRGGBB`, `\x{00a7}x`, Patchouli `$(...)` (до 60 символов внутри), значения-ключи
  `{...}` (например `{atm9.quest...}`), цветовые коды `&0`…`&r`/`&x` и литеральные `\n`
  (защищаются как токены, чтобы модель их не потеряла).
- **Цвета `§x`** — не жёсткие токены: удаляются перед запросом и переносятся из исходника
  после перевода (`restore_formatting`: ведущие коды и хвостовой сброс по строкам).
- **`validate_translation`** (провайдеры): бренд-исключение (перевод = исходник) действует
  только для аббревиатур — все буквы исходника (без токенов и цветовых кодов) заглавные,
  например `AE2`, `RF`, `PvP`. Цифры и коды `&x`/`§x` сами по себе брендом не считаются,
  поэтому `Hello &6traveler&r,` или `Find 3 apples` без перевода больше не принимаются.
- **`needs_translation`** пропускает пустые строки, пути, строки без букв, чисто технические
  ключи, уже русские строки (и смешанные — только если в них нет кириллицы вместе с латиницей).
- **`looks_truncated`** ищет потерянные числа/цифры, обрывы на предлоге/союзе, хвостовой пробел
  и т. п.; список допустимых английских окончаний (`with`, `to`, `of`…) сверяется с русским
  последним словом.
- **Бренды**: если исходник похож на бренд/аббревиатуру (есть цифры или все буквы заглавные)
  и перевод совпадает с исходником — это валидный `Retain`.

## 6. Ресурспак (`pack.rs`, `game.rs`)

- `pack_format < 4` → `ru_RU.lang` (строки экранируются: `\n`, `\r`), иначе `ru_ru.json`.
- `write_resource_pack`: пишет во временный `.tmp`, затем переименовывает; старый файл
  сохраняется в `.zip.bak` (не перезаписывая существующий бэкап).
- `write_resource_pack_from`: создаёт/обновляет `target` на основе `source` (все записи
  копируются, переводы `namespaces` вливаются), не меняя `source` при `source != target`;
  `copy_resource_pack`: копия пака без изменений (для книг без lang).
- `update_resource_pack`: читает выбранный zip, сливает `ru_ru`-локализации по namespace
  (старые ключи сохраняются, новые/изменённые перезаписываются), дубли целевых путей
  отбрасываются, остальные записи копируются потоково как есть; перед заменой — `.zip.bak`.
  `write_resource_pack_from`/`copy_resource_pack` используют тот же механизм.
- `write_pack_skeleton`: zip только с `pack.mcmeta` — заготовка для книг, когда lang-строк нет.
- `append_entries`: добавляет/заменяет произвольные файлы в существующем zip (страницы книг
  Patchouli), сохраняя остальные записи и `pack.mcmeta`; пишет через `.tmp` + rename,
  `.bak` создаёт, только если его ещё нет, дубли в переданном списке отсекает.
- `enable_resourcepack`: ищет `resourcepacks/` рядом с `mods`, канонизирует пути и дописывает
  имя пака в `options.txt` (tmp+rename, бэкап `options.txt.bak`); при пустом `instance_root`
  пишет предупреждение.
- Защита пользовательского пака (K1): `last_pack_path` сохраняется только для паков,
  созданных приложением; путь, совпадающий с чужим пакетом, при удалении пропускается.

## 7. Интерфейс (`app.rs`)

- Тема (тёмная/светлая), шрифты с поддержкой кириллицы; окно 1120×760 (минимум 860×560).
- `logic()` вызывает `request_repaint`: мгновенно на события, 80 мс во время перевода,
  100 мс при активных тостах, 150 мс при скане/проверке.
- Живой статус использует `Progress`: `phase`, `phase_started`, `phase_deadline`, батчи,
  `attempt/max_attempts`, `model`, счётчики (`translated_now`, `retries`, `recovered`, `lost`,
  `cache_hits`, `library_hits`, `skipped`).
- Журнал: локальное время (`GetLocalTime` на Windows, UTC иначе), цветные бейджи
  ИНФО/ОК/МОДЕЛЬ/ВАЖНО/ОШИБКА, виртуализированный список (`show_rows`, высота 19 px),
  фильтры «Всё / Важно / Модель / Ошибки», поиск, автопрокрутка, копирование видимых строк,
  очистка, лимит 800 строк.
- Тосты: до 4 одновременно, правый верхний угол, автоматическое затухание.
- Прогресс-бар анимируется (`animate_value_with_time`, 0.35 с); спарклайн скорости хранит
  32 сэмпла (средняя скорость по батчам, строк/с).
- Чекбоксы «Переводить книги Patchouli» (`settings.books`) и «Переводить квесты FTB Quests»
  (`settings.quests`); переключение запускает перескан.
- Таблица модов: колонки «Книги» (`book_done/book_total`, ✓ зелёным при готовности, тултип
  «переведено X из Y · осталось Z · страниц …», сортировка `SortKey::BooksDone` по
  `books_todo()`, затем по `book_total`), «Стр. книг» (`SortKey::Books`, тултип
  «готово / к переводу / записать в пак») и «Квесты» (`quest_keys_done/quest_keys`,
  «к переводу N стр.» или «записать W кл.», `SortKey::Quests`; строки/«к переводу» для
  синтетической записи берутся из `display_strings()`/`display_todo()`). Кнопка запуска:
  «Перевести N строк и M стр. книг», «Перевести M стр. книг», «Перевести квесты: K строк»,
  «Записать M стр. книг в ресурспак» (когда `pages_todo == 0`, но `pages_write > 0`); сводки
  по книгам и квестам. Фильтр «Только непереведённые»:
  `needs_work() || book_done < book_total || has_quest_work()`; «Скрыть без
  локализации/книг/квестов» прячет `!has_content()`. Фаза `Phase::Quests` показывает свой
  прогресс («Квесты FTB Quests: ключей X/Y»).
- Подсказки объясняют цвета: жёлтый в «Книги»/«Квесты»/«Статус» — ещё ничего не переведено,
  серый — частично, зелёный — готово; жёлтые строки журнала («ВАЖНО») — предупреждения.
- Конфликты исходников (`model::source_conflicts`) — только по выбранным модам без ошибок;
  баннер показывает ключ и победителя (последний мод по списку), подсказка — что это и что
  делать; список пересчитывается после смены выбора модов. `sync_pack_name_to_existing`
  подставляет имя выбранного готового zip в «Имя пака» и снимает «авто».

## 8. Ошибки и устойчивость

- Поток перевода обёрнут в `catch_unwind`; паника превращается в `Event::Failed`.
- Поток сканирования защищён от паники сбросом состояния (S-1 — см. аудит).
- Конфиг, кэш, пак и `options.txt` пишутся атомарно (tmp + rename); перед заменой — бэкап.
- Библиотека открывается в WAL с `busy_timeout 5s`; при сканировании — read-only.
- Ограничения чтения: 16 МиБ на lang-файл в скане, 64 МиБ на запись из zip, 1 МиБ на метаданные
  модов, 10 МиБ на HTTP-ответ, 64 МиБ на файл кэша.

## 9. Что дальше

Книги Patchouli реализованы по [BOOKS_SPEC.md](BOOKS_SPEC.md) и доработаны 25.12.2026; квесты
FTB Quests — по [QUESTS_SPEC.md](QUESTS_SPEC.md) 26.12.2026. Осталось проверить на реальных
сборках (ATM10 — modern, ATM9 — legacy) с Qwen 35B и в игре. Открытые пункты аудита (P2/P3):
[`docs/audit/README.md`](audit/README.md).
