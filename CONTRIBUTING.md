# Как внести вклад в MC Mods RU

Спасибо, что хотите помочь с переводом модов Minecraft на русский! Проект небольшой,
поэтому правила простые.

## Окружение

- Windows 10/11 (основная платформа; `options.txt`, локальное время в журнале и часть
  путей завязаны на Windows).
- Стабильный Rust с поддержкой edition 2024 (1.85+).
- Для скрипта чистки `scripts/clean_corrupted.mjs` — Node.js 22+.
- Для ручной проверки перевода — запущенный `llama-server` (llama.cpp) или
  OpenAI-совместимый API.

## Перед изменениями

Не трогайте живые данные пользователя (`%APPDATA%\mcmod-ru`: `config.json`,
`library\library.db`, `cache\translations.json`, `progress\progress.json`). Для опытов
задайте отдельный каталог:

```powershell
$env:MCMOD_RU_HOME = "$env:TEMP\mcmod-ru-dev"
```

## Проверка

```powershell
cargo fmt --all -- --check
cargo test --locked
cargo build --release
```

- Юнит-тесты живут рядом с кодом в `#[cfg(test)] mod tests`; сейчас их **82**.
- Форматирование обязательно (`cargo fmt`); CI проверяет `fmt` и `test` на Windows.
- Предупреждения `clippy` полезно разбирать, но их наличие не блокирует PR.
- Если меняете логику токенов, валидации или библиотеки — добавьте тест на новое
  поведение (см. `src/text.rs`, `src/library.rs`, `src/providers.rs`, `src/translate.rs`).

## Что и где менять

| Задача | Файлы |
|---|---|
| Интерфейс, панели, журнал, тосты | `src/app.rs`, `src/model.rs` |
| Разбор `.jar` и lang-файлов | `src/scan.rs`, `src/lang.rs`, `src/packsource.rs` |
| Токены, цвета, эвристики обрывов | `src/text.rs` |
| Промпт, JSON-схема, HTTP, повторы | `src/providers.rs`, `src/translate.rs` |
| SQLite-библиотека и кэш | `src/library.rs`, `src/translate.rs` |
| Сборка и дописывание ресурспака | `src/pack.rs` |
| Версия игры, `pack_format`, `options.txt` | `src/game.rs` |
| Настройки, провайдеры, `MCMOD_RU_HOME` | `src/settings.rs` |
| Книги Patchouli (`en_us` → `ru_ru`) | `src/books.rs`, `docs/BOOKS_SPEC.md` |

## Стиль коммитов и документации

- Коммиты — короткие, в повелительном наклонении, с префиксом по желанию:
  `fix:`, `feat:`, `docs:`, `refactor:`, `style:`, `test:`.
- Тексты интерфейса, комментарии и документация — на русском языке.
- Комментарии пишем «почему», а не «что»; не добавляйте шумных комментариев.
- Не коммитьте `config.json`, ключи API, `.zip`-паки и результаты прогонов.
- Не добавляйте зависимости без необходимости и не меняйте `Cargo.lock` вручную.

## Документация

- [README.md](README.md) — обзор, быстрый старт, CLI, ограничения.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — устройство модулей и потоков данных.
- [docs/CHANGELOG.md](docs/CHANGELOG.md) — история изменений.
- [docs/audit/README.md](docs/audit/README.md) — что исправлено и что осталось по аудиту.
- [docs/BOOKS_SPEC.md](docs/BOOKS_SPEC.md) — спека и статус реализации книг Patchouli.

## Хорошие первые задачи

- P2/P3-пункты из [docs/audit/README.md](docs/audit/README.md): интеграционные тесты
  (K1, миграция кэша, `update_resource_pack`), ограничение размера JSON-кэша, чекпоинт WAL,
  отмена во время HTTP/sleep, `catch_unwind` вокруг сканирования.
- Проверка перевода книг Patchouli на Apotheosis и в игре (см. [docs/BOOKS_SPEC.md](docs/BOOKS_SPEC.md)).
- Непереведённые строки из [README.md](README.md) (раздел «Ограничения», бренды и проценты).
