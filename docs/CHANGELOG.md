# История изменений MC Mods RU

Хронология по датам и коммитам ветки `main`. Подробности по устройству —
в [ARCHITECTURE.md](ARCHITECTURE.md), статус аудита — в [audit/README.md](audit/README.md).

## 29.12.2026 — подготовка к открытию исходного кода

- **Лицензия и сообщество**: добавлены `LICENSE` (MIT), `SECURITY.md`, `CODE_OF_CONDUCT.md`
  (Contributor Covenant 2.1), `README.en.md`, шаблоны issue/PR, `dependabot.yml`,
  `.gitattributes`, `.editorconfig`; в `Cargo.toml` — `license`, `repository`, `readme`,
  `rust-version = "1.96"` (минимальная версия с учётом зависимостей), `publish = false`.
- **README и CONTRIBUTING**: разделы «Приватность и сеть», «Участие в проекте», «Лицензия»;
  актуальные счётчики тестов; убраны локальные пути и неформальная лексика из примеров.
- **CI и релизы**: `ci.yml` дополнительно запускает информационный `cargo clippy`; новый
  `release.yml` по тегу `v*` собирает `mcmod-ru.exe`, упаковывает zip и публикует GitHub Release.
- **Безопасность**: `openai_url_error()` проверяет URL без наивного `starts_with` (домены
  `localhost.evil.example` и `localhost@evil.example` больше не считаются локальными);
  HTTPS-проверка для OpenAI выполняется и при сохранении настроек, и перед каждым запросом
  (`providers.rs`); ключ API маскируется в тексте ошибок провайдера (`[redacted]`); у `Settings`
  отключён `Debug`, чтобы ключ не мог попасть в лог.
- **Чистота репозитория**: `.gitignore` закрывает локальные данные приложения (`config.json`,
  `library.db`, кэш, `progress.json`, `*.zip`, `*.jsonl`); история git переписана без личной
  почты в метаданных коммитов и без локальных путей в документах; старые объекты удалены,
  короткие хэши коммитов в `CHANGELOG.md` и `docs/audit/` обновлены под новую историю.
- **Тесты**: 121/121 (добавлены проверки URL OpenAI и маскировки ключа).

## 27.12.2026 — понятные предупреждения, бюджет батчей и имя нового пака

- **«Строк в запросе» работает**: `batch_char_budget(batch_size)` (210 символов на строку,
  минимум 4200) заменил жёсткий лимит 4200 в lang (`translate.rs`), книгах (`BOOK_CHAR_BUDGET`
  удалён) и квестах (`QUEST_CHAR_BUDGET` удалён). При 60 строках бюджет — 12 600 символов;
  на ATM10 средний батч квестов вырос с ~29 до ~51 строки, книг — до ~60, lang — до 60.
  В журнал пишется число батчей и лимиты запроса.
- **Конфликты исходников**: `model::source_conflicts` возвращает `SourceConflict` (все варианты
  выбранных модов и победитель — последний по списку), учитывает только выбранные моды без
  ошибок и пересчитывается при смене галочек. В таблице — сводка с объяснением (что это, почему
  и что делать), в `--dry-run` — варианты и победитель.
- **Жёлтые подсветки**: подсказки колонок «Книги», «Квесты», «Статус» и жёлтых строк журнала
  («ВАЖНО») объясняют значение цвета.
- **Имя пака при «Учитывать готовый ресурспак»**: при выборе пака имя подставляется из файла;
  если оно совпадает с именем выбранного zip — переводы дописываются в него на месте, если
  изменено — создаётся новый zip в папке вывода на основе готового (`pack::write_resource_pack_from`
  и `copy_resource_pack`), исходный файл не меняется. `last_pack_path` запоминает только паки,
  созданные приложением. Тесты: 119.

## 26.12.2026 — квесты FTB Quests (modern и legacy)

- **Зачем**: в крупных сборках (ATM10, ATM9) основная часть текста — в `config/ftbquests/quests`,
  а не в lang-файлах модов; без квестов перевод сборки остаётся дырявым.
- **Новые модули**:
  - `src/snbt.rs` — SNBT-парсер/сериализатор со спанами байтов (`Node.start`/`end`),
    `quote`, `write_key`, `Node::as_text()`; 7 тестов (включая спаны для точечной замены,
    комментарии без сдвига смещений, экранирование).
  - `src/quests.rs` — `detect_mode` (`Modern` — `lang/en_us*`, `Legacy` — главы), `scan` →
    `QuestCounts`, `make_entry` (синтетический `ModEntry`), `collect_sources`,
    `translate_dir`/`translate_dir_with`, `QuestTranslation`, `QuestMissEntry`; 7 тестов.
- **Modern (FTB Quests 1.21+, Lang Splitter)**: читает `lang/en_us.snbt` и `lang/en_us/**`
  (ключи `<тип>.<HEX-ID>.<title|quest_subtitle|quest_desc|chapter_subtitle>`, значения —
  строки и плоские списки); `effective_ru` учитывает приоритет split-файлов `lang/ru_ru/...`
  над корнем; пишет консолидированный `lang/ru_ru.snbt` и исправляет испорченные значения в
  существующих split-файлах, чтобы Lang Splitter не перекрыл перевод старым английским;
  `.tmp` + rename, `<имя>.mcmod-ru.bak` перед первой правкой.
- **Legacy (FTB Quests 1.20.1)**: точечная замена строковых литералов полей `title`,
  `subtitle`, `description`, `chapter_subtitle`, `lock_message`, `hover` по спанам в
  `chapters/`, `reward_tables/`, `chapter_groups.snbt`, `data.snbt`; поддеревья `item`,
  `icon`, `tag`, `nbt`, `id` пропускаются; `<файл>.mcmod-ru.bak` — источник английских
  оригиналов для повторного сканирования (счётчики остаются полными).
- **Текст и промпт**: `text::token_re` защищает значения `{...}`, коды `&x` и литеральные
  `\n`; добавлен `PromptKind::{Plain, Book, Quest}` (`build_prompt_kind`,
  `request_many_ex`, `judge_kind`), квестовый промпт требует сохранять маркеры, цвета и
  переносы строк; `quest_needs_translation` пропускает пустые строки, русские, `{...}` и
  id/пути.
- **Исправление `validate_translation`**: бренд-исключение (перевод = исходник) теперь только
  для аббревиатур из одних заглавных букв в исходнике без токенов/цветовых кодов; раньше
  `Hello &6traveler&r,` и `Find 3 apples` без перевода принимались как валидные. Старые
  записи кэша/библиотеки с такими «переводами» будут переведены заново.
- **Скан и настройки**: `ScanOptions { quests, quests_dir }`; синтетическая запись FTB Quests
  добавляется даже без `.jar`; `Settings::quests` (по умолчанию `true`) и `quests_dir()`
  (`<instance_root>/config/ftbquests/quests` или рядом с `mods_dir`).
- **Пайплайн (`translate.rs`)**: секция 2c после книг, `prune_dead_keys` учитывает строки
  квестов, `Outcome { quest_keys, quest_strings, quest_misses }`, отчёт
  `translation-report.json` (`quest_keys`, `quest_strings`, `quest_misses`); при квестах без
  lang/книг создаётся каркас пака; `quest_done` — только если записаны ключи или есть пропуски.
- **UI/CLI (`app.rs`, `model.rs`, `main.rs`)**: чекбокс «Переводить квесты FTB Quests»,
  колонка «Квесты» (`SortKey::Quests`), `display_strings()`/`display_todo()`, `Phase::Quests`
  и отдельная полоса прогресса, сводка и кнопка запуска, фильтр «Скрыть без
  локализации/книг/квестов», `quests_summary`; `--scan`/`--run`/`--dry-run` печатают сводку
  квестов; обновлены тексты справки и счётчики.
- **Проверка**: `cargo fmt --all`, `cargo test` — **111/111** (+18 к 93: `snbt` 7, `quests` 7,
  `scan` +1, `settings` +1, `text` +1, `providers` +1), `cargo build` без предупреждений.
  Изолированные прогоны на реальных фикстурах ATM10 (modern: 9057 ключей, 9924 строки) и
  ATM9 (legacy: 648 полей, 809 строк) с mock-сервером: повторный скан — `0` к переводу,
  бэкапы созданы, структура SNBT сохранена. Живой прогон с Qwen 35B и проверка в игре — впереди.
  Подробности — [QUESTS_SPEC.md](QUESTS_SPEC.md).

## 25.12.2026 — доработка книг Patchouli и колонка «Книги»

- **Почему книги не переводились / не считались** (разбор на 8 книгах сборки и живом паке):
  - сканировались только страницы **без** готового `ru_ru`, а `ru_ru` в jar и в выбранном паке
    не учитывался как готовый (Apotheosis: 129 `ru_ru`-страниц в jar, BloodMagic: 210 в паке);
  - `heading` не входил в белый список, а `#`-плейсхолдеры шаблонов (`#text`, `#heading`,
    `#footer`, `#flavor`, `#recipe`, `#itemN`) и `en_us/templates/` считались страницами/строками;
  - книги с текстом в lang-ключах (Ars Nouveau, Botania, Mystical Agriculture) не оценивались
    по покрытию ключей;
  - строки, не прошедшие `judge`, больше не повторялись по одной и не попадали в отчёт.
- **Скан (`scan.rs`, `books.rs`, `packsource.rs`)**:
  - `packsource::load_book_pages` читает `assets/<ns>/patchouli_books/<book>/ru_ru/**/*.json`
    из выбранного пака (без `templates/`); ошибка чтения — предупреждение, не срыв скана;
  - `scan_jar` после lang-цикла собирает `BookLangMap` (`existing`, `!needs_translation`,
    библиотека, кэш) и вызывает `books::scan` с `ScanContext { pack_books, cache, lang }`;
  - `BookCounts` считает **все** включённые книги и страницы с литералами: `books`, `books_done`,
    `pages`, `pages_done`, `pages_todo`, `pages_write`, `strings`, `strings_todo`
    → `ModEntry.book_total/book_done/book_pages/book_pages_done/book_todo/book_pages_write/book_strings/book_strings_todo`;
  - `templates/` и книги с `"use_resource_pack": false` исключаются; `book_done` требует ещё
    отсутствия непокрытых lang-ключей (`keys_todo`) и битых JSON.
- **Белый список и строки**: добавлен `heading`; пропускаются `#`-плейсхолдеры без пробелов;
  `#Level` в `text.rs` (цветовой токен) не затронут; `book_needs_translation` проверяет
  кириллицу вне токенов `$(...)`.
- **Перевод (`books.rs`)**:
  - `translate_with` принимает `FnMut(&[String], Option<&str>) -> Vec<Result<String, Miss>>`;
    `BookTranslation { files, pages, strings, misses }` — `pages`/`strings` считают только
    реально изменённые/записанные страницы и строки;
  - строки, уже взятые из jar/пака/кэша, в запрос не идут; частично переведённая страница
    дополняется (из jar-`ru_ru`, пака, кэша, модели) и перезаписывается; страница в паке
    перекрывает jar целиком, поэтому неполная пак-страница обновляется; полный jar-`ru_ru`
    в пак не пишется, пока страницы там нет; страница, покрытая только кэшем, пишется в пак;
  - `Err(Miss)` из батча повторяется по одной строке до `BOOK_RETRY_ATTEMPTS = 2` раз с
    подсказкой `retry_hint` под причину (`Truncated`/`LineBreaks`/`Broken`/`Untranslated`/
    `Absent`/`Empty`); батч целиком `Absent` в повторы не идёт;
  - `BookMissEntry { mod_name, page, source, reason }` → `BookTranslation.misses`,
    `Outcome.book_misses`, `book_misses` в `*.translation-report.json` и строки лога
    «без перевода N».
- **UI и CLI (`app.rs`, `model.rs`, `main.rs`, `translate.rs`)**:
  - новая колонка **«Книги»** (`SortKey::BooksDone`): `done/total` книг, ✓ зелёным при
    готовности, тултип «переведено X из Y · осталось Z · страниц …», сортировка по
    `books_todo()`, затем по `book_total`;
  - прежняя колонка страниц переименована в **«Стр. книг»** (`SortKey::Books`), тултип
    «готово / к переводу / записать в пак»;
  - `BooksSummary { books, books_done, pages, pages_done, pages_todo, pages_write, strings,
    strings_todo }` + `books_summary`; `ModEntry::has_content/has_book_work/needs_work/books_todo`;
  - футер: сводка «Книги: X/Y переведено · страниц A/B, к переводу C стр. · записать в пак D стр.»,
    кнопка «Записать N стр. книг в ресурспак» при `pages_todo == 0 && pages_write > 0`,
    `has_work = todo > 0 || pages_write > 0`;
  - фильтр «Только непереведённые»: `needs_work() || book_done < book_total`; зелёный статус
    только при `book_done == book_total && book_pages_write == 0`;
  - `on_scan_done`: лог и тост с книгами (`переведено X/Y`, страницы); `--scan`, `--run`,
    `--dry-run` печатают книги/страницы/запись в пак.
- **Тесты**: +11 (итого **93/93**): `heading_is_translated_and_template_placeholders_are_skipped`,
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
- **Проверка**: `cargo fmt --all -- --check`, `cargo test` (93/93), `cargo build --release`;
  изолированный прогон (`MCMOD_RU_HOME` на временной папке, копия живого пака) `--scan` и
  `--dry-run` — живой пак не изменялся. Живой перевод с моделью не выполнялся: локальный
  `llama-server` на 127.0.0.1:8080 в сессии был недоступен.

## 24.12.2026 — книги Patchouli

- **Новый модуль `src/books.rs`**: минимальный путь перевода книг Patchouli по
  [BOOKS_SPEC.md](BOOKS_SPEC.md) — то же приложение, тот же `ru_ru`-ресурспак, один чекбокс.
  - **Скан**: `assets/<ns>/patchouli_books/<book>/en_us/<rel>.json` → `ru_ru/<rel>.json`;
    страницы с готовым `ru_ru` в jar и книги с `"use_resource_pack": false` в
    `data/.../book.json` пропускаются; `book_pages`/`book_strings`/`book_todo` в `ModEntry`.
    Моды только с книгами теперь попадают в список и могут переводиться без lang-файлов.
  - **Что переводится**: только значения `name`, `description`, `title`, `text`, `extra_text`,
    `link_text`, `subtitle`, `landing_text`; поддеревья `macros` и служебные поля (`icon`,
    `flag`, рецепты, id, `*_color` и т.п.) не обходятся. Пропускаются пустые строки,
    id/lang-ключи без пробелов с `:` или `.`, уже русский текст; кириллица внутри `$(...)`
    не мешает переводу английской фразы.
  - **Перевод**: общий с lang кэш (хит для книги — только при совпадении числа `\n`), батчи по
    `batch_size` и 4200 символов, `request_many(..., book = true)` с правилами про маркеры
    `[[n]]` и «не длиннее оригинала», `judge` для книг требует совпадения числа `\n`
    (`Miss::LineBreaks` — «сбиты переводы строк»). Кэш-ключи книг защищены от чистки
    (`books::collect_sources`).
  - **Пак**: `write_pack_skeleton` (zip с одним `pack.mcmeta` для книг без lang) и
    `append_entries` (добавление/замена страниц в том же zip через `.tmp` + rename, `.bak`
    только если его ещё нет, остальные записи и `pack.mcmeta` сохраняются).
  - **UI и CLI**: чекбокс «Переводить книги Patchouli» (`settings.books`, по умолчанию `true`,
    перескан при переключении), столбец «Книги» с сортировкой, фаза `Phase::Books` в живом
    статусе, строка «Книги: N страниц, M строк · к переводу K стр.», кнопка запуска
    «Перевести N строк и M стр. книг», итоги в тосте/журнале, `book_pages`/`book_strings` в
    `Outcome`, `translation-report.json`, `--scan`/`--run`/`--dry-run`, справка `--help`.
  - **Тесты**: +11 (итого **82/82**): белый список и `macros`, id/lang-ключи, кириллица в
    макросе, валидация путей, фейковый jar (скан → ru_ru JSON → пак), кэш-хит без модели,
    проверка `\n` в `judge`, books-only jar в скане, `append_entries`, флаг `books` в конфиге.
- **Ограничения** (как в спеке): литеральные `name`/`landing_text` в `data/.../book.json`
  остаются английскими; `use_resource_pack: false` и книги 1.16–1.18 (страницы в `data/`)
  не поддерживаются; переполнение страниц смягчается только промптом; GuideME — вне рамок;
  переводы книг живут в JSON-кэше, а не в `library.db`.

## 24.12.2026 — порядок в репозитории и P1-доработки

- **P1-правки библиотеки и перевода** (`2600f31`): в записях `library.db` хранятся
  `model` и `prompt_version`; при равном `trust_rank` запись заменяется, если сменилась
  модель/версия промпта; `lookup_valid` обновляет `use_count` и `last_used_at`; добавлен
  `vacuum()` после массовых прогонов; батчевый harvest значений пака; удалён избыточный
  индекс `idx_mod_exact`.
- **Бренды и `Retain`** (`2600f31`): для оставшихся на латинице строк один повтор с
  подсказкой «переведи, это не бренд», затем запись `Origin::Retain` (`target = source`).
- **Кэш** (`2600f31`): в файле хранятся метаданные `{model, prompt_version, salt}`,
  «мёртвые» ключи чистятся (`prune_dead_keys`).
- **Структура репозитория**: все файлы перенесены из вложенной папки `mcmod-ru/` в корень
  (`48b1268`), ветка `main` — единственная основная и с плоской структурой; `master`
  синхронизирован/удалён. Добавлены `docs/ARCHITECTURE.md`, `docs/CHANGELOG.md`,
  `docs/audit/README.md`, `CONTRIBUTING.md`, баннер `assets/banner.svg`, CI
  (`.github/workflows/ci.yml`), обновлены `README.md` и `.gitignore`.
- **Качество кода**: `cargo fmt --all` (форматирование по rustfmt), убраны 4 неиспользуемых
  `mut` — сборка без предупреждений; тесты **71/71**.
- **Аудит**: применены P0/P1-исправления из отчётов — `K1`, `C-1` (частично), `S-6`…`S-11`,
  `N-1`, `N-2`, `N-8`, `N-10`, `N-11` (см. [audit/README.md](audit/README.md)).

## 23.12.2026 — P0-токены, скрипт чистки, живой журнал, чистка UI

- **P0: токены, цвета, обрывы** (`b5bcddc`):
  - `%`-плейсхолдеры переработаны: printf/Java-форматы, `%TOKEN%`, без ложных срабатываний
    на «25% chance»; защита от мусора вида `%CУрон`, `50% c% шанс`;
  - цвета `§x` снимаются перед запросом и восстанавливаются из исходника
    (`restore_formatting`), не ломая перевод;
  - выдуманные маркеры `[[n]]` при отсутствии токенов удаляются;
  - эвристики обрыва перевода (`looks_truncated`): потерянные цифры, висячие предлоги/союзы,
    хвостовой пробел; классификация промахов и дозапросы;
  - скрипт `scripts/clean_corrupted.mjs` (Node.js 22+): чистит испорченные записи
    `library.db` (только машинные) и `cache/translations.json`, по умолчанию dry-run,
    `--apply` с бэкапами `*.bak-<дата>`, параметры `--home`, `--db`, `--cache`, `--model`,
    `--prompt-version`; описание в README.
- **Аудит P1** (ветка `main` до переноса, затем синхронизировано в `2600f31`):
  `f91a865` K1/C-1; `be75773` S-6; `2b8a575` S-7; `6f3f01e` S-8; `573c39c` S-9;
  `b861edd` S-10; `2991034` S-11; `2a3c3a7` N-1; `14a776e` N-2; `8b1416f` N-8;
  `fa13c7a` N-10/N-11; `56d1645` документация аудита.
- **Живой журнал и строка статуса** (`b79accb`): фазы `Prepare/Request/RetryWait/Verify/Recover/Save/Build`
  с таймерами, счётчики, спарклайн скорости, цветной виртуализированный журнал с фильтрами,
  поиском и копированием, тосты, плавный прогресс-бар; `last_pack_path` сохраняется для
  созданных приложением паков.
- **Чистка UI** (`08a4673`): «Версия игры» без чисел `pack_format`, удалены глоссарий и режим
  записи напрямую в `resourcepacks` (`install_to_game`), `apply_instance_root` не трогает
  `out_dir`, разгружена левая панель; выбор версии игры запоминается (`auto_format`).
- **Перенос проекта** в корень репозитория (`37ba2a2`, `3a9df96`, `79b9c99`,
  `ed70003`, `773a84a` в локальной ветке `master`; содержимое вошло в `main`).

## 22.12.2026 — SQLite-библиотека и исправления

- SQLite-библиотека переводов `library.db` (схема v1): области `global`/`mod`, происхождение
  `Model/Mod/Pack/Manual/Import/Retain`, доверие/`reviewed`, режимы `Auto`/`Reviewed`,
  валидация при записи и чтении, JSONL-экспорт/импорт, миграция старого `translations.json`,
  CLI `--library-stats`/`--library-export`/`--library-import`.
- Исправлено накопление ресурспаков со старыми названиями (`3894464`): предыдущий пак
  приложения удаляется после успешной записи нового, чужие файлы не трогаются.
- Установлен и подключён Hy-MT3-1.8B (llama.cpp, alias `hy-mt3-1.8b`) — появляется в списке
  моделей; основной конфиг остался на `qwen3.5-9b`.

## 21.12.2026 — Patchouli и токены

- Защита токенов Patchouli `$(...)` в `text.rs` (регулярка `\$\([^)]{0,60}\)`), тест
  `protects_patchouli_syntax`; тесты 43/43.
- Спайк книг Patchouli: ресурспак с `ru_ru`-веткой перекрывает `en_us` в игре; спека —
  [BOOKS_SPEC.md](BOOKS_SPEC.md).

## 20.12.2026 — переход на llama.cpp

- Провайдер Ollama заменён на llama.cpp: `/v1/chat/completions`, JSON-схема через
  `response_format`, `chat_template_kwargs.enable_thinking=false`, список моделей
  из `/v1/models`; старые конфиги (`Ollama`, `ollama_*`) читаются через serde-alias.
- Дефолты: `http://127.0.0.1:8080`, модель `qwen3.5-9b`.

## Ранее (декабрь 2026)

- **13.12.2026** — «учитывать готовый ресурспак» и structured output JSON-схемой против
  пропусков строк в ответе модели.
- **Первые коммиты** (`b176421`, `591a880`) — каркас проекта.

## Таблица коммитов `main` (22–24.12.2026)

| Коммит | Дата | Что |
|---|---|---|
| `b176421` | 22.12 05:46 | Первый коммит |
| `591a880` | 22.12 05:58 | Добавлен проект mcmod-ru |
| `3894464` | 22.12 08:15 | Исправлено накопление ресурспаков со старыми названиями |
| `b79accb` | 23.12 04:19 | Добавлен живой журнал и строка статуса перевода |
| `08a4673` | 23.12 04:35 | Упрощены выбор версии игры и левая панель настроек |
| `f91a865` | 23.12 06:15 | fix: P0 K1/C-1 — не трогать пользовательский пак, требовать HTTPS для OpenAI |
| `c095dc0` | 23.12 06:16 | docs: отметить P0-правки K1/C-1 |
| `be75773` | 23.12 06:19 | fix: P1 S-6 — путь миграции кэша, флаг, UPSERT |
| `2b8a575` | 23.12 06:20 | fix: P1 S-7 — сохранять ручной `auto_format` в настройках |
| `6f3f01e` | 23.12 06:22 | fix: P1 S-8 — не записывать старые машинные переводы как `Manual` |
| `573c39c` | 23.12 06:24 | fix: P1 S-9 — поддержка 1.21.9+ и 26.x |
| `b861edd` | 23.12 06:25 | fix: P1 S-10 — валидация путей пака и `out_dir` |
| `2991034` | 23.12 06:27 | fix: P1 S-11 — пустой `instance_root`, канонические пути, атомарный `options.txt` |
| `2a3c3a7` | 23.12 06:28 | fix: P1 N-1 — дедупликация целевых `ru_ru`, бэкап |
| `14a776e` | 23.12 06:30 | fix: P1 N-2 — экранирование `\n`/`\r` в legacy `.lang` |
| `8b1416f` | 23.12 06:33 | fix: P1 N-8 — лимиты чтения zip/HTTP/метаданных |
| `fa13c7a` | 23.12 06:35 | fix: P1 N-10/N-11 — `Retain` брендов, смешанные строки |
| `56d1645` | 23.12 06:35 | docs: отметить P1-правки как применённые |
| `b5bcddc` | 23.12 23:04 | fix: P0 — токены `%`, цвета `§x`, маркеры, обрывы + скрипт чистки |
| `48b1268` | 24.12 | refactor: перенести проект в корень репозитория |
| `2600f31` | 24.12 | fix: P1 — `model/prompt_version`, `Retain`, счётчики, `VACUUM`, метаданные кэша |
| — | 24.12 | docs/ci/style: README, ARCHITECTURE, CHANGELOG, аудит, CONTRIBUTING, CI, rustfmt |
| — | 24.12 | feat: перевод книг Patchouli (сканирование, ru_ru-страницы в общем паке, UI/CLI, тесты 82/82) |
