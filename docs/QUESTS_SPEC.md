# Перевод квестов FTB Quests — спека и статус

Статус: **реализовано 26.12.2026** (`src/quests.rs`, `src/snbt.rs`, интеграция в `scan.rs`,
`translate.rs`, `model.rs`, `settings.rs`, `app.rs`, `main.rs`). Проверено на реальных
фикстурах формата (ATM10 — modern, ATM9 — legacy) через `--scan`/`--dry-run`/`--run` с
тестовым mock-сервером; **живой прогон с Qwen 35B и проверка в игре — следующий шаг**.

## Зачем

Крупные сборки (ATM10, ATM9 и другие) держат основную часть геймплейного текста не в lang-файлах
модов, а в квестах FTB Quests: `config/ftbquests/quests`. Без них перевод сборки остаётся
дырявым: интерфейс по-русски, а задания и описания — по-английски. Квесты лежат вне `.jar`,
поэтому нужен отдельный источник в общем пайплайне `scan → translate → запись`.

## Два формата FTB Quests

| | Modern (FTB Quests 1.21+) | Legacy (FTB Quests 1.20.1) |
|---|---|---|
| Где тексты | `lang/en_us.snbt` и `lang/en_us/**/*.snbt` (Lang Splitter) | Внутри глав: `chapters/*.snbt`, `reward_tables/*.snbt`, `chapter_groups.snbt`, `data.snbt` |
| Формат ключа | `<тип>.<HEX-ID>.<подключ>` | Поля SNBT-объектов |
| Что переводится | `title`, `quest_subtitle`, `quest_desc`, `chapter_subtitle` | `title`, `subtitle`, `description`, `chapter_subtitle`, `lock_message`, `hover` |
| Куда пишется | `lang/ru_ru.snbt` (консолидированный) + починка испорченных split-файлов `lang/ru_ru/...` | На месте, точечная замена строковых литералов |
| Резервная копия | `<файл>.mcmod-ru.bak` перед первой правкой | `<файл>.mcmod-ru.bak` перед первой правкой; **источник английских строк** при повторном скане |
| В ресурспак | Не пишется (файлы уже в сборке) | Не пишется (файлы уже в сборке) |

Определение формата (`quests::detect_mode`): `Modern`, если в `lang/` есть `en_us.snbt` или
`en_us/**/*.snbt`; `Legacy`, если есть `chapters/**/*.snbt` или `chapter_groups.snbt`; иначе
`None` (предупреждение в журнал, запись не создаётся).

## Где ищутся квесты

`Settings::quests_dir()`:

- если задан `instance_root` — `<instance_root>/config/ftbquests/quests`;
- иначе — `config/ftbquests/quests` рядом с `mods_dir` (если `mods_dir` указывает на корень
  сборки или на `minecraft`, берётся соседний `config/`).

Флаг `settings.quests` (по умолчанию `true`) — чекбокс «Переводить квесты FTB Quests» в UI
и поле `quests` в `config.json`.

## Синтетическая запись в скане

`scan::scan` в конце (после обхода `.jar`, даже если `.jar` нет вовсе) вызывает `quests::scan`
и добавляет в `ScanReport.mods` запись `quests::make_entry`:

- `is_quests = true`, `file_name = name = "FTB Quests"`, `mod_id = "ftbquests"`,
  `source_path = quests_dir`;
- `quest_legacy`, `quest_keys`, `quest_keys_done`, `quest_strings`, `quest_strings_todo`,
  `quest_keys_write`;
- `has_content() == true`, `has_quest_work()` — есть строки к переводу или ключи к записи
  (только запись из кэша тоже считается работой).

В `library.db` и ресурспак квесты **не пишутся**: переводы идут в общий JSON-кэш
(`prune_dead_keys` не удаляет строки квестов — `quests::collect_sources`). Если lang-строк и
книг нет, а квесты записаны — создаётся ресурспак-каркас с одним `pack.mcmeta`
(`write_pack_skeleton`), чтобы у прогона был предсказуемый результат в папке вывода.

## Что переводится и что пропускается

`quest_needs_translation(text)` — строка пропускается, если:

- пустая или без букв после снятия токенов;
- уже содержит кириллицу **вне токенов** (значит, уже переведена);
- целиком в `{...}` (значение-ключ `{atm9.quest...}`, вставка `{@pagebreak}`, `{image:...}`);
- без пробелов и содержит `:`/`/`/`\` (похоже на id или путь).

Значение квеста — `QuestText::Single(String)` или `QuestText::List(Vec<String>)`
(`quest_desc` и `description` — списки абзацев). Строки списка переводятся поэлементно;
пустые элементы и элементы-ключи остаются как есть.

Валидность готового перевода (`quest_translation_valid`): непустой, **то же число `\n`**, что
в исходнике, и `translation_valid(source, translated)` (кириллица, сохранены токены `[[n]]`,
цветовые коды `§x`, `&x`, значения `{...}`, число переводов строк; бренд-исключение — только
для аббревиатур из одних заглавных букв). Невалидный или отсутствующий перевод берётся из кэша
(`cached_valid`), иначе строка уходит в перевод.

Литеральные `\n` внутри строк SNBT и коды `&x` защищаются общими токенами `text::protect`
(добавлены в `text::token_re`), поэтому модель обязана их сохранить, а `judge` проверяет
баланс токенов и переводов строк.

## Modern: `lang/en_us* → lang/ru_ru*`

- **Чтение.** `load_locale(lang_dir, locale)` читает `<locale>.snbt` и `<locale>/**/*.snbt`
  (split-файлы рекурсивно, сортировка по имени), лимит файла 32 МиБ. Ошибка разбора файла —
  предупреждение в журнал, файл пропускается. Ключи `en_us` фильтруются
  `is_translation_key`: ровно три сегмента `<kind>.<HEX-ID>.<subkey>`, где `subkey` ∈
  `title`, `quest_subtitle`, `quest_desc`, `chapter_subtitle`.
- **Приоритет `ru_ru`.** Lang Splitter загружает split-файлы `lang/ru_ru/...` поверх корневого
  `lang/ru_ru.snbt` (порядок обхода — по именам). `effective_ru` повторяет это: корень, затем
  split-файлы; последний найденный вариант — действующий.
- **Готовность.** `modern_has_ru` = `effective_ru(key)` покрывает строку. `keys_write`
  считает ключи, у которых корневой `ru_ru.snbt` не покрывает источник **или** в каком-либо
  split-файле лежит невалидное («испорченное») значение (`part_has_bad_value`).
- **Перевод.** Уникальные строки без валидного `effective_ru` и без валидного кэша
  переводятся батчами (`batch_size`, бюджет `batch_char_budget(batch_size)`), `PromptKind::Quest`;
  одиночные повторы при `Err(Miss)`; удачные — в кэш.
- **Запись.**
  - `lang/ru_ru.snbt` — консолидированная карта всех ключей `en_us`, для которых есть русский
    текст (для списка — хотя бы один переведённый элемент; непереведённые элементы остаются
    английскими). Формат: `{\n\tkey: "value"\n\tkey: ["a" "b"]\n}\n`, строки экранируются
    (`snbt::quote`).
  - Каждый существующий split-файл `lang/ru_ru/...`, где значение ключа испорчено, а ключ
    теперь полностью переведён (`unresolved == 0`), обновляется этим итоговым значением —
    иначе старый английский из split-файла перекрыл бы корневой перевод.
  - Запись только при изменении содержимого: `.tmp` + rename; перед первой правкой файла —
    `<имя>.mcmod-ru.bak`.
- **Счётчики.** `keys_written`/`strings_written` — только реально изменённые ключи и строки
  (валидный корневой ключ, который не менялся, не входит). `misses` — по элементу на
  непереведённую строку.

## Legacy: правка глав на месте

- **Файлы.** `data.snbt`, `chapter_groups.snbt`, `chapters/*.snbt`, `reward_tables/*.snbt`
  (только корневые `.snbt` в этих папках, по алфавиту). Лимит файла 32 МиБ; ошибка разбора —
  предупреждение, файл пропускается.
- **Обход.** `snbt::parse` → дерево с байтовыми спанами. В `Compound` поля
  `LEGACY_TEXT_FIELDS` (`title`, `subtitle`, `description`, `chapter_subtitle`,
  `lock_message`, `hover`) дают поле с `field_id` (порядковый номер); поддеревья
  `LEGACY_SKIP_SUBTREES` (`item`, `icon`, `tag`, `nbt`, `id`) не обходятся вовсе — в них
  `title`/`description` относятся к предметам/NBT, а не к тексту. У списка строковыми
  элементами считаются только элементы-строки (числа/объекты пропускаются), у одиночной
  строки — сам узел.
- **Источник английского.** Если рядом есть `<файл>.mcmod-ru.bak` и число элементов поля
  совпадает, `source_items` берутся из бэкапа; иначе — из текущего файла. Благодаря этому
  после патча `scan` по-прежнему видит полный объём (`keys = N/N`, `strings_todo = 0`), а не
  только остаток.
- **Готовность.** Текущее значение элемента валидно (`quest_translation_valid`) → не трогаем.
  Иначе поле попадает в `fields_to_write`, строка — в `work` (и в `pending`, если нет в кэше).
- **Запись.** Для каждого поля собираются замены `(start, end, snbt::quote(translated))` по
  спанам `LegacyItem`; замены применяются **с конца файла**, чтобы не сбить смещения
  предыдущих. Файл переписывается, только если что-то изменилось: `.tmp` + rename, бэкап
  `<файл>.mcmod-ru.bak` один раз (существующий не перезаписывается). В журнал — строка на
  файл: `Квесты: chapters/x.snbt — строк N (резервная копия: x.snbt.mcmod-ru.bak)`.
- **Что не трогается.** Значения-ключи `{...}`, id/пути, поддеревья `item`/`icon`/`tag`/
  `nbt`/`id`, форматирование и комментарии вне заменённых строковых литералов (заменяется
  только сам литерал со спанами).

## Промпт, повторы, отчёт

- `PromptKind::Quest` (`translate::build_prompt_kind`): к общим правилам добавляются
  требования сохранять маркеры `[[n]]`, цветовые коды `&x`/`§x`, переносы строк `\n`,
  не переводить id и ключи `{...}` вроде `{atm9.quest...}`; `judge_kind` проверяет баланс
  токенов и (для квестов/книг) переводы строк.
- Батчи: `make_batches(pending, batch_size, batch_char_budget(batch_size))`, до 3 попыток на
  батч внутри `request_many_ex`; при `Err(Miss)` — повтор по одной строке (`translate_one`).
- Неудачные строки → журнал `Квесты: строка без перевода (<причина>): <текст>` и
  `QuestMissEntry { key, source, reason }`; ключ в modern — сам lang-ключ, в legacy —
  `<файл>#<field_id>`.
- `Outcome.quest_keys`, `Outcome.quest_strings`, `Outcome.quest_misses` (число); в
  `*.translation-report.json` — `quest_keys`, `quest_strings`, `quest_misses`.
- `quest_done` (квесты считаются сделанными) = режим определён и (`keys > 0` или есть
  пропуски): при полностью готовых квестах пустой каркас пака не создаётся.

## UI и CLI

- `Settings.quests = true` по умолчанию, чекбокс «Переводить квесты FTB Quests» с подсказкой.
- `ModEntry`: `is_quests`, `quest_legacy`, `quest_keys`, `quest_keys_done`, `quest_strings`,
  `quest_strings_todo`, `quest_keys_write`; `has_quest_work()`; `display_strings()` /
  `display_todo()` для колонок «Строк» / «К переводу».
- Таблица: колонка **«Квесты»** (`SortKey::Quests`) — `готово/всего`, «к переводу N стр.» или
  «записать W кл.», ✓ при готовности; сортировка по `display_strings()`/`display_todo()`.
- Низ окна: сводка «Квесты FTB Quests: ключей X/Y · строк N (к переводу K) · записать ключей W»,
  кнопка запуска с квест-строками, отдельная полоса прогресса и фаза `Phase::Quests`
  («Квесты FTB Quests: ключей X/Y»), фильтр «Скрыть без локализации/книг/квестов».
- CLI: `--scan <mods> --instance <root>`, `--run <mods> --dry-run`, `--run <mods>` (с `quests`
  в конфиге); вывод — строка «FTB Quests … квесты FTB Quests (1.21+, lang): ключей 5508/9057 ·
  строк 9924 (к переводу 3855) · записать ключей 9057», в `--dry-run` — «dry-run: квесты
  FTB Quests: …», в итогах `--run` — «квесты: N ключей, M строк».

## Проверка на фикстурах (26.12.2026)

Фикстуры — реальные деревья квестов ATM10 и ATM9 (склонированы во временную папку для
изучения формата; тексты квестов и награды — All Rights Reserved, в репозиторий не входят).

- **ATM10 (modern, 1.21.1)**: 71 файл `lang/en_us*`, 9234 ключа. До перевода: `ключей 5508/9057 ·
  строк 9924 (к переводу 3855) · записать ключей 9057`; в `lang/ru_ru.snbt` уже было 5508
  валидных русских значений. Прогон `--run` с mock-сервером (изолированная копия,
  `MCMOD_RU_HOME` во временной папке): `обновлено ключей 9057 · строк 9924 · файлов 63`,
  создано 62 бэкапа `.mcmod-ru.bak`, повторный `--scan` — `9057/9057 · к переводу 0 · записать 0`.
  В корне `ru_ru.snbt` старые валидные переводы сохранены (например «Еда и фермерство»),
  новые написаны, испорченные split-значения заменены.
- **ATM9 (legacy, 1.20.1)**: 67 глав и `reward_tables/`. До перевода: `ключей 14/648 · строк 809
  (к переводу 795) · записать ключей 634` (всего 648 полей с переводимым текстом, 14 из них
  уже были валидными русскими). После `--run` с mock-сервером: 141 файл `.mcmod-ru.bak`; повторный
  `--scan` — `648/648 · к переводу 0 · записать 0`; соседние данные SNBT (предметы, иконки,
  `tag`/`nbt`, ключи `{atm9.quest...}`, комментарии) не изменены; `&x`-коды и `\n` сохранены.
- **Оговорка.** Mock-сервер только проверяет механику (скан → перевод → запись → повторный скан →
  бэкапы → сохранность структуры). Качество реального перевода (Qwen 35B) и отображение в игре —
  ещё не проверялись.
- **Известная особенность.** Тексты ATM10/ATM9 написаны под All Rights Reserved; переводы
  чужих сборок нельзя распространять без разрешения авторов (см. `README.md` этих сборок).

## Тесты (26.12.2026)

- `snbt.rs` (7): `parses_ftb_lang_file_with_dotted_keys_and_lists`,
  `tracks_spans_for_surgical_replacement`, `quote_escapes_control_characters_and_quotes`,
  `preserves_numbers_comments_and_escapes_on_roundtrip`, `rejects_unclosed_structures`,
  `raw_text_tokens_are_told_apart_from_numbers_and_booleans`,
  `comment_lines_are_blanked_without_moving_offsets`.
- `quests.rs` (7): `modern_scan_counts_missing_and_untranslated_ru`,
  `modern_translate_writes_root_updates_bad_split_part_and_backs_up`,
  `modern_legacy_split_directory_overrides_root_for_coverage`,
  `modern_cache_only_work_is_write_only`,
  `invalid_cached_or_existing_translation_is_not_trusted`,
  `legacy_scan_patches_in_place_and_preserves_other_snbt`,
  `collect_sources_covers_modern_and_skips_non_text`.
- `scan.rs`: `quests_are_added_as_synthetic_entry_even_without_jars`; `settings.rs`:
  `quests_flag_is_read_from_config`; `text.rs`:
  `protects_quest_braces_formatting_and_literal_newlines`; `providers.rs`:
  `digits_and_color_codes_do_not_turn_english_into_a_brand`.
- Всего в проекте — **121 тест** (`cargo test`, на 29.12.2026; на момент реализации квестов было 111).

## Ограничения и что не сделано

- Modern: пишется по формату FTB Quests 1.21.x с Lang Splitter (`lang/ru_ru.snbt`,
  `lang/ru_ru/...`); другие раскладки lang-файлов не поддерживаются. Файлы с синтаксисом,
  который не разбирает `snbt.rs`, пропускаются с предупреждением.
- Legacy: поддерживаются поля из белого списка; `title`/`description` внутри `item`/`icon`/
  `tag`/`nbt`/`id` не переводятся; вложенные списки строк (список списков) не обрабатываются;
  `hover` у изображений переводится, но `image`/`width`/`x`/`y` не трогаются.
- Legacy-правки меняют файлы сборки на месте; без `.mcmod-ru.bak` откат невозможен —
  бэкап создаётся один раз и не перезаписывается.
- Квесты не пишутся в `library.db` (только JSON-кэш) и не попадают в ресурспак: для переноса
  перевода на другую сборку/машину нужны сами файлы квестов (или кэш + повторный прогон).
- `PROMPT_VERSION` не менялся, но общий кэш теперь хранит и строки квестов; при смене модели
  кэш очищается целиком (соль зависит от модели).
- Живой прогон на Qwen 35B и проверка в игре — впереди (см. план в Obsidian).
