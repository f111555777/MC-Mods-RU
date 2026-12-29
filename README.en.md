# MC Mods RU

[Русский](README.md) | English summary

**MC Mods RU** is a free, open-source (MIT) Windows desktop application that translates
Minecraft mods into Russian. It collects English localization files from `.jar` mods,
translates them with a local [llama.cpp](https://github.com/ggml-org/llama.cpp) server
(`llama-server`) or any OpenAI-compatible API, and packages the result as a regular
`ru_ru` resource pack. Mods themselves are not modified.

The full documentation is in Russian (see [README.md](README.md) and [docs/](docs/)).

## What it does

- Scans `mods`, reads `en_us.json` (1.13+) and legacy `en_us.lang` (1.12, including cp1251),
  and respects translations already present in a mod or in an existing resource pack.
- Translates in batches with JSON-schema structured output, token/placeholder protection,
  validation, retries, a SQLite translation library and a JSON cache.
- Translates Patchouli guidebooks (mirrored `ru_ru` pages in the same resource pack).
- Translates FTB Quests: modern 1.21+ (`lang/ru_ru.snbt`) and legacy 1.20.1 (in-place chapter
  edits with `.mcmod-ru.bak` backups).
- Builds or updates `ru_ru` resource packs atomically; optionally enables the pack in
  `options.txt`.
- Has a GUI with a live log and a CLI for scanning, dry runs and translation.

## Requirements and build

- Windows 10/11 and stable Rust 1.96+ (edition 2024; tested with 1.100).
- For translation: a running `llama-server` (default `http://127.0.0.1:8080`) or an
  OpenAI-compatible HTTPS endpoint with an API key.

```powershell
cargo test --locked
cargo build --release
.\target\release\mcmod-ru.exe
```

## Privacy and network

- No telemetry, analytics, ads, auto-updates or donation/paid modules.
- The only outgoing requests go to the provider you configure (local `llama-server` or the
  chosen OpenAI-compatible API). Only the prompt and the strings selected for translation
  are sent; local paths, config, cache, library and the API key are not included.
- Cloud mode accepts `https://` only (`http://127.0.0.1`, `http://localhost` and
  `http://[::1]` are allowed for local servers); the check runs on save and before every request.
- The API key is stored locally in plain text in `%APPDATA%\mcmod-ru\config.json`
  (and `config.json.bak`) — a documented limitation. See [SECURITY.md](SECURITY.md).
- App data (`config.json`, `library.db`, cache, progress) stays on your machine. Never attach
  it, API keys or local paths to public issues.

## Contributing, security, license

- [CONTRIBUTING.md](CONTRIBUTING.md) — development setup and pull request rules.
- [SECURITY.md](SECURITY.md) — how to report a vulnerability privately.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Contributor Covenant 2.1.
- [LICENSE](LICENSE) — MIT License, © 2026 vverx. The software is provided "as is",
  without warranty. This project is not affiliated with Mojang, Microsoft or Minecraft.
