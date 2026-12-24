# Архитектура MC Mods RU

Документ описывает, из чего состоит приложение, как проходит строка от `.jar` до ресурспака
и где что хранится. Актуально на 24.12.2026 (82 теста, схема библиотеки v1, `PROMPT_VERSION = "v2"`,
книги Patchouli переведены и встроены в общий пайплайн).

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
        SCAN["scan.rs<br/>обход mods и разбор .jar"]
        BOOKS["books.rs<br/>книги Patchouli<br/>en_us → ru_ru"]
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
    SCAN --> SRC
    SCAN --> LIB
    SCAN -->|"ScanReport: ModEntry + строки"| TR
    TR --> TXT
    TR --> PR
    TR --> LIB
    TR --> BOOKS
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
| `src/main.rs` | ~340 | Разбор аргументов CLI, печать отчётов, запуск eframe (`MC Mods RU`, 1120×760). |
| `src/app.rs` | ~2280 | Всё окно egui: тема и шрифты, панель настроек, таблица модов (включая столбец «Книги»), живой статус, спарклайн, журнал, тосты, диалоги выбора папок. |
| `src/model.rs` | ~415 | `ModEntry`, `NamespaceLangs`, `ScanReport`, `LogLevel`, `LogLine`, `Phase`, `Progress` (+ сохранение/загрузка `progress.json`), сводки `lang_summary`/`books_summary`. |
| `src/settings.rs` | ~370 | `Settings` и `ProviderKind`, значения по умолчанию (`books = true`), загрузка/сохранение `config.json`, `MCMOD_RU_HOME`, `config_dir`/`data_dir`, проверка HTTPS для OpenAI. |
| `src/scan.rs` | ~460 | Рекурсивный обход `mods`, чтение метаданных (`fabric.mod.json`, `mods.toml`, `mcmod.info`), извлечение `en_us`/`ru_ru` из jar, вызов `books::scan`, слияние с готовым паком, подсчёт `todo`/библиотеки/кэша. |
| `src/books.rs` | ~980 | Книги Patchouli: пути `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json` → `ru_ru`, пропуск готовых `ru_ru` и `use_resource_pack: false`, белый список ключей (без `macros` и служебных поддеревьев), `scan`, `collect_sources`, `translate_selected`/`translate_with` (кэш, батчи, отмена, лог), `BookTranslation`. |
| `src/lang.rs` | ~180 | Разбор/сериализация JSON-локализаций (плоские и вложенные ключи), legacy `.lang`, BOM, декодирование cp1251, имена файлов `ru_ru.json` / `ru_RU.lang`. |
| `src/packsource.rs` | ~100 | `load(&Path)` — чтение всех `assets/<ns>/lang/ru_ru.json` из выбранного zip (лимит 64 МиБ на запись). |
| `src/text.rs` | ~720 | Защита жёстких токенов маркерами `[[n]]` (включая Patchouli `$(...)`), удаление/восстановление цветов `§x`, проверка баланса токенов, артефакты `%`, эвристики обрыва и `needs_translation`. |
| `src/providers.rs` | ~520 | HTTP-клиент `ureq`: llama.cpp (`/v1/chat/completions`, `/v1/models`) и OpenAI-совместимый (`/chat/completions`, `/models`), structured output, разбор ответа, валидация переводов, повторы на уровне ошибок API. |
| `src/translate.rs` | ~1905 | Оркестрация прогона: очередь, батчи, кэш `translations.json`, lookup в библиотеке, запросы, `judge` (включая книжную проверку `\n` и `Miss::LineBreaks`), `request_many` с ретраями, дозапросы, `Retain`, этап книг, запись пака (`write_pack_skeleton`/`append_entries`), отчёт о пропусках, `Outcome`, события для UI. |
| `src/library.rs` | ~1450 | SQLite-библиотека переводов (WAL): схема v1, `lookup_valid`, `put_global_batch`/`put_mod_batch`, harvest, импорт/экспорт JSONL, миграция старого кэша, статистика, `vacuum`. |
| `src/pack.rs` | ~690 | `write_resource_pack` / `write_pack_skeleton` (новый zip), `update_resource_pack` (дописать lang в готовый), `append_entries` (добавить/заменить файлы книг в существующем zip), `pack.mcmeta`, санитизация имени, `.tmp` + `.bak`. |
| `src/game.rs` | ~375 | Определение корня сборки и версии Minecraft, таблица `PACK_FORMATS`, `pack_format_for`, включение пака в `options.txt` (атомарно, с бэкапом). |
| `scripts/clean_corrupted.mjs` | ~520 | Node.js 22+ скрипт чистки испорченных записей в `library.db` и `translations.json`. |

Тесты (`#[cfg(test)]`) распределены по модулям: `text.rs` — 14, `providers.rs` — 11,
`library.rs` — 10, `pack.rs` — 8, `books.rs` — 7, `game.rs` — 6, `translate.rs` — 6,
`lang.rs` — 5, `model.rs` — 5, `settings.rs` — 5, `app.rs` — 2, `scan.rs` — 2,
`packsource.rs` — 1. Итого **82 теста** (`cargo test`).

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
   - остальные разбиваются на батчи: не больше `batch_size` строк и не больше **4200**
     символов на запрос (`make_batches`).
3. **Запрос (`providers.rs`)**
   - `build_prompt` отправляет JSON-объект `{"0": "строка", ...}` с инструкцией перевести
     значения на русский и сохранить ключи;
   - `response_schema` формирует строгое JSON-схему: свойства `"0".."N-1"`, все в `required`,
     `additionalProperties: false`;
   - для llama.cpp: `response_format` как json_schema + `chat_template_kwargs.enable_thinking = false`,
     температура из настроек; таймауты: connect 20 с, запрос 300 с;
   - для OpenAI-совместимого: тот же чат без схемы (обычный JSON), ключ в `Authorization`.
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
  `settings.books`). Ищет `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json`; путь
  валидируется (без `..`, `\`, `:`, только `.json`). Страницы с готовым
  `ru_ru`-файлом в jar и книги с `"use_resource_pack": false` в
  `data/<ns>/patchouli_books/<book>/book.json` пропускаются. `book_pages` — страницы
  хотя бы с одной переводимой строкой, `book_strings` — число строк, `book_todo` — страницы
  к переводу. Моды только с книгами попадают в список (ошибка битого lang-файла снимается).
- **Белый список строк**: `name`, `description`, `title`, `text`, `extra_text`, `link_text`,
  `subtitle`, `landing_text` на любой глубине. Поддеревья `macros`, `icon`, `flag`, `category`,
  `type`, `item`, `recipe*`, `entity`, `images`, `url`, `advancement`, `trigger`, `entries`,
  `multiblock`, `anchor`, `sortnum`, `x`, `y`, `priority`, `secret`, `turnin`, `book_texture`,
  `model`, `creative_tab`, `use_blocky_font`, `show_progress`, `use_resource_pack`, `i18n`
  и ключи `*_color` не обходятся вовсе. Пропускаются пустые строки, `needs_translation() == false`,
  строки без пробелов с `:` или `.` (id/lang-ключи) и строки, где кириллица есть вне токенов.
- **Перевод (`books::translate_selected` → `translate_with`)**: заново открывает jar по
  `ModEntry.source_path`, читает страницу (лимит 8 МиБ), берёт уникальные строки. Сначала
  ищет их в общем с lang кэше (кэш-хит принимается только при совпадении числа `\n`),
  остальное режет на батчи (`settings.batch_size`, бюджет 4200 символов, `BOOK_CHAR_BUDGET`)
  и зовёт `request_many(..., book = true)` — промпт с правилами про маркеры `[[n]]` и
  «не длиннее оригинала», `judge` дополнительно требует совпадения числа `\n`.
  Результаты кладутся в кэш; неудачные строки логируются и не меняют исходник.
- **Запись**: изменённые страницы сериализуются `to_vec_pretty` + `\n` в
  `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>.json`; путь в паке — зеркальный.
  `books::collect_sources` возвращает исходные строки книг, чтобы `prune_dead_keys` не удалил
  их из общего кэша.
- **Пак**: если lang-строк нет, а книги есть, создаётся `write_pack_skeleton` (zip с одним
  `pack.mcmeta`); в готовый пак (`existing_pack`) lang-файлы не пишутся, только книги.
  Затем `pack::append_entries` добавляет/заменяет страницы, сохраняя остальные записи и
  `pack.mcmeta`, через `.tmp` + rename (`.bak` — если его ещё нет).
- **Отчёт и итоги**: `Outcome.book_pages` (записанные страницы), `Outcome.book_strings`
  (переведённые строки); в `translation-report.json` добавлены `book_pages` и `book_strings`.
  Исходные строки книг не пишутся в `library.db` — только в общий кэш переводов.

## 4. Хранение данных

`config_dir()` = `%APPDATA%\mcmod-ru`, если не задана переменная `MCMOD_RU_HOME`
(она полностью заменяет каталог данных — удобно для изолированных проверок).

| Файл | Формат | Примечания |
|---|---|---|
| `config.json` | JSON `Settings` | tmp+rename, бэкап `config.json.bak`; BOM снимается; битый конфиг → копия `.json.bad` и значения по умолчанию. Старые поля (`Ollama`, `ollama_url`, `ollama_model`, `glossary_path`, `install_to_game`) читаются/игнорируются. |
| `cache/translations.json` | `{ metadata: {model, prompt_version, salt}, entries: { "<sha256(salt+0+text)>": "перевод" } }` | Лимит чтения 64 МиБ; соль = `"<model>\|<PROMPT_VERSION>\|"`; при несовпадении соли кэш очищается; повреждённый файл → `translations.json.bad`; мёртвые ключи удаляются. Общий для lang и страниц книг Patchouli. |
| `library/library.db` | SQLite, WAL, `user_version = 1` | Таблицы `global_entries` и `mod_entries`; см. ниже. Переводы книг сюда не пишутся. |
| `progress/progress.json` | JSON `Progress` | Рантайм-поля (`phase`, счётчики, батчи) помечены `#[serde(skip)]` и в файл не пишутся. |
| `<pack>.zip` | zip | `pack.mcmeta` (`pack_format`, `description`), `assets/<ns>/lang/ru_ru.json` (1.13+) или `ru_RU.lang` (1.12), `assets/<ns>/patchouli_books/<book>/ru_ru/<rel>.json`. |
| `<pack>.translation-report.json` | JSON | Создаётся при пропусках или переведённых книгах: `{pack, book_pages, book_strings, entries: [{namespace, key, mod_name, source, reason}]}`. |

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
  `&#RRGGBB`, `\x{00a7}x`, Patchouli `$(...)` (до 60 символов внутри).
- **Цвета `§x`** — не жёсткие токены: удаляются перед запросом и переносятся из исходника
  после перевода (`restore_formatting`: ведущие коды и хвостовой сброс по строкам).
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
- `update_resource_pack`: читает выбранный zip, сливает `ru_ru`-локализации по namespace
  (старые ключи сохраняются, новые/изменённые перезаписываются), дубли целевых путей
  отбрасываются, остальные записи копируются потоково как есть; перед заменой — `.zip.bak`.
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

## 8. Ошибки и устойчивость

- Поток перевода обёрнут в `catch_unwind`; паника превращается в `Event::Failed`.
- Поток сканирования защищён от паники сбросом состояния (S-1 — см. аудит).
- Конфиг, кэш, пак и `options.txt` пишутся атомарно (tmp + rename); перед заменой — бэкап.
- Библиотека открывается в WAL с `busy_timeout 5s`; при сканировании — read-only.
- Ограничения чтения: 16 МиБ на lang-файл в скане, 64 МиБ на запись из zip, 1 МиБ на метаданные
  модов, 10 МиБ на HTTP-ответ, 64 МиБ на файл кэша.

## 9. Что дальше

Книги Patchouli реализованы по [BOOKS_SPEC.md](BOOKS_SPEC.md) (осталось проверить на
Apotheosis и в игре). Открытые пункты аудита (P2/P3): [`docs/audit/README.md`](audit/README.md).
