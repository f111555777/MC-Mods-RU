#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod books;
mod game;
mod lang;
mod library;
mod model;
mod pack;
mod packsource;
mod providers;
mod quests;
mod scan;
mod settings;
mod snbt;
mod text;
mod translate;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        Some("--scan") => {
            let dir = args.get(1).cloned().unwrap_or_default();
            let pack = flag_value(&args, "--pack");
            let instance = flag_value(&args, "--instance");
            cli_scan(&dir, pack.as_deref(), instance.as_deref())?;
            return Ok(());
        }
        Some("--run") => {
            let dir = args.get(1).cloned().unwrap_or_default();
            let limit = args
                .iter()
                .position(|a| a == "--limit")
                .and_then(|i| args.get(i + 1))
                .and_then(|v| v.parse::<usize>().ok());
            let pack = flag_value(&args, "--pack");
            let dry_run = args.iter().any(|arg| arg == "--dry-run");
            let instance = flag_value(&args, "--instance");
            cli_run(
                &dir,
                limit,
                pack.as_deref(),
                dry_run,
                instance.as_deref(),
                args.iter().any(|arg| arg == "--enable-resourcepack"),
            )?;
            return Ok(());
        }
        Some("--help") | Some("-h") => {
            println!(
                "MC Mods RU\n\n  mcmod-ru                  запустить приложение\n  mcmod-ru --scan <папка> [--pack <zip>] [--instance <root>]   показать список модов, книг Patchouli и квестов FTB Quests\n  mcmod-ru --run <папка> [--limit N] [--pack <zip>] [--dry-run] [--instance <root>] [--enable-resourcepack]  перевести локализацию, книги Patchouli и квесты FTB Quests и собрать ресурспак\n  mcmod-ru --library-stats                         показать статистику библиотеки\n  mcmod-ru --library-export <файл.jsonl>            экспортировать библиотеку\n  mcmod-ru --library-import <файл.jsonl>            импортировать библиотеку\n"
            );
            return Ok(());
        }
        Some("--library-stats") => {
            let settings = settings::Settings::load();
            let path = crate::library::resolve_path(&settings);
            match crate::library::Library::open_read(&path)? {
                Some(library) => {
                    let stats = library.stats()?;
                    println!("Библиотека: {}", stats.path.display());
                    println!(
                        "Всего: {} (global: {}, mod: {}, проверенных: {})",
                        stats.total, stats.global, stats.mod_entries, stats.reviewed
                    );
                    for (origin, count) in &stats.by_origin {
                        println!("  {origin}: {count}");
                    }
                }
                None => println!("Библиотека не найдена: {}", path.display()),
            }
            return Ok(());
        }
        Some("--library-export") => {
            let file = flag_value(&args, "--library-export")
                .ok_or_else(|| anyhow::anyhow!("--library-export <файл.jsonl>"))?;
            let settings = settings::Settings::load();
            let library =
                crate::library::Library::open_read(&crate::library::resolve_path(&settings))?
                    .ok_or_else(|| anyhow::anyhow!("библиотека не найдена"))?;
            let count = library.export(&file)?;
            println!("экспортировано {count} записей в {file}");
            return Ok(());
        }
        Some("--library-import") => {
            let file = flag_value(&args, "--library-import")
                .ok_or_else(|| anyhow::anyhow!("--library-import <файл.jsonl>"))?;
            let settings = settings::Settings::load();
            let mut library =
                crate::library::Library::open(&crate::library::resolve_path(&settings))?;
            let report = library.import(std::path::Path::new(&file))?;
            println!(
                "импортировано: записано {} · пропущено {} · отброшено {}",
                report.written, report.skipped, report.rejected
            );
            return Ok(());
        }
        _ => {}
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([860.0, 560.0])
            .with_title("MC Mods RU — перевод модов Minecraft"),
        ..Default::default()
    };
    eframe::run_native(
        "MC Mods RU",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )?;
    Ok(())
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn cli_scan(dir: &str, pack: Option<&str>, instance: Option<&str>) -> anyhow::Result<()> {
    let mut settings = settings::Settings::load();
    if let Some(instance) = instance {
        settings.instance_root = instance.to_string();
        settings.apply_instance_root()?;
    }
    let path = Path::new(dir).to_path_buf();
    // Явно переданная папка важнее корня сборки из конфига.
    let path = if path.is_dir() {
        path
    } else {
        PathBuf::from(&settings.mods_dir)
    };
    if !path.is_dir() {
        anyhow::bail!("папка не найдена: {}", path.display());
    }
    if let Some(pack) = pack {
        settings.existing_pack = true;
        settings.existing_pack_path = pack.to_string();
    }
    let mut scan_opts = scan::ScanOptions {
        reuse_existing: settings.reuse_existing,
        skip_non_latin: settings.skip_non_latin,
        books: settings.books,
        quests: settings.quests,
        quests_dir: settings.quests_dir(),
        pack_path: settings.pack_path(),
        cache: Some(translate::open_cache(&settings)),
        library: crate::library::open_read_for_settings(&settings),
        library_mode: settings.library_mode,
    };
    let report = scan::scan(&path, &mut scan_opts);
    for m in &report.mods {
        let status = match &m.error {
            Some(err) => format!("ошибка: {err}"),
            None if m.is_quests => {
                let mode = if m.quest_legacy {
                    "1.20.1, главы"
                } else {
                    "1.21+, lang"
                };
                format!(
                    "квесты FTB Quests ({mode}): ключей {}/{} · строк {} (к переводу {}) · записать ключей {}",
                    m.quest_keys_done,
                    m.quest_keys,
                    m.quest_strings,
                    m.quest_strings_todo,
                    m.quest_keys_write
                )
            }
            None if !m.has_content() => "нет en_us/книг/квестов".to_string(),
            None => {
                let mut text = if m.has_langs() {
                    format!(
                        "{} строк, {} к переводу (библиотека: {}, кэш: {})",
                        m.strings, m.todo, m.library_strings, m.cache_strings
                    )
                } else {
                    "только книги".to_string()
                };
                if m.book_total > 0 {
                    text.push_str(&format!(
                        " · книги: {}/{}, страниц: {} (готово {}, к переводу {}), строк: {} (к переводу {}), записать в пак: {} стр.",
                        m.book_done,
                        m.book_total,
                        m.book_pages,
                        m.book_pages_done,
                        m.book_todo,
                        m.book_strings,
                        m.book_strings_todo,
                        m.book_pages_write
                    ));
                }
                text
            }
        };
        println!("{:<45} {:<28} {}", m.file_name, m.mod_id, status);
    }
    println!(
        "\nвсего .jar: {} · с локализацией: {} · с книгами: {} · с квестами: {} · без локализации: {}",
        report.mods.iter().filter(|m| !m.is_quests).count(),
        report.mods.iter().filter(|m| m.has_langs()).count(),
        report.mods.iter().filter(|m| m.book_total > 0).count(),
        report.mods.iter().filter(|m| m.is_quests).count(),
        report.jars_without_lang
    );
    Ok(())
}

fn cli_run(
    dir: &str,
    limit: Option<usize>,
    pack: Option<&str>,
    dry_run: bool,
    instance: Option<&str>,
    enable_resourcepack: bool,
) -> anyhow::Result<()> {
    let mut settings = settings::Settings::load();
    if let Some(instance) = instance {
        settings.instance_root = instance.to_string();
        settings.apply_instance_root()?;
    }
    if let Some(pack) = pack {
        settings.existing_pack = true;
        settings.existing_pack_path = pack.to_string();
    }
    if enable_resourcepack {
        settings.enable_resourcepack = true;
    }
    // В обычном режиме CLI принимает папку mods; в режиме сборки берётся путь из instance_root.
    if Path::new(dir).is_dir() {
        settings.mods_dir = dir.to_string();
    }
    let path = PathBuf::from(&settings.mods_dir);
    if !path.is_dir() {
        anyhow::bail!("папка mods не найдена: {}", path.display());
    }
    if let Some(game_dir) = game::game_dir(&settings.mods_dir) {
        if let Some(version) = game::detect_version(&game_dir) {
            match game::pack_format_for(&version) {
                Some(format) => {
                    settings.pack_format = format;
                    println!("Версия игры: {version} · pack_format {format}");
                }
                None => println!(
                    "Версия игры {version} неизвестна — pack_format: {}",
                    settings.pack_format
                ),
            }
        }
    }
    settings.max_strings = limit;
    let mut scan_opts = scan::ScanOptions {
        reuse_existing: settings.reuse_existing,
        skip_non_latin: settings.skip_non_latin,
        books: settings.books,
        quests: settings.quests,
        quests_dir: settings.quests_dir(),
        pack_path: settings.pack_path(),
        cache: Some(translate::open_cache(&settings)),
        library: crate::library::open_read_for_settings(&settings),
        library_mode: settings.library_mode,
    };
    let report = scan::scan(&path, &mut scan_opts);
    let mods: Vec<model::ModEntry> = report
        .mods
        .into_iter()
        .filter(|m| m.has_content())
        .collect();
    println!(
        "модов с локализацией, книгами или квестами: {} (с локализацией: {}, с книгами: {}, с квестами: {})",
        mods.iter().filter(|m| !m.is_quests).count(),
        mods.iter().filter(|m| m.has_langs()).count(),
        mods.iter().filter(|m| m.book_total > 0).count(),
        mods.iter().filter(|m| m.is_quests).count()
    );
    for warning in &report.warnings {
        println!("предупреждение: {warning}");
    }

    if dry_run {
        let todo: usize = mods
            .iter()
            .map(|m| {
                m.namespaces
                    .iter()
                    .map(|ns| ns.entries.len())
                    .sum::<usize>()
            })
            .sum();
        println!("dry-run: строк в языковых файлах: {todo}");
        if settings.books {
            let books = model::books_summary(&mods, false);
            if books.books > 0 {
                println!(
                    "dry-run: книг Patchouli: {}/{} переведено · страниц: {} (готово {}, к переводу {}), строк: {} (к переводу {}) · записать в пак: {} стр.",
                    books.books_done,
                    books.books,
                    books.pages,
                    books.pages_done,
                    books.pages_todo,
                    books.strings,
                    books.strings_todo,
                    books.pages_write
                );
            }
        }
        if settings.quests {
            let quests = model::quests_summary(&mods, false);
            if quests.keys > 0 {
                println!(
                    "dry-run: квесты FTB Quests: ключей {}/{} переведено · строк: {} (к переводу {}) · записать ключей: {}",
                    quests.keys_done,
                    quests.keys,
                    quests.strings,
                    quests.strings_todo,
                    quests.keys_write
                );
            }
        }
        let conflicts = model::source_conflicts(&mods);
        println!(
            "dry-run: конфликтов namespace/key с разными исходниками: {}",
            conflicts.len()
        );
        for conflict in conflicts.iter().take(10) {
            let variants: Vec<String> = conflict
                .variants
                .iter()
                .map(|(mod_name, source)| format!("{mod_name}: {source:?}"))
                .collect();
            println!(
                "  {}/{}: {} · в паке победит «{}»",
                conflict.namespace,
                conflict.key,
                variants.join(" <> "),
                conflict.winner_mod
            );
        }
        println!("dry-run: файлы и кэш не изменялись, запросы к LLM не отправлялись");
        return Ok(());
    }

    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    std::thread::spawn(move || translate::run_job(settings, mods, tx, cancel));

    let mut last_percent = 0usize;
    let mut finished = false;
    for event in rx {
        match event {
            translate::Event::Log(line) => println!("{}", line.message),
            translate::Event::Progress(p) => {
                let percent = (p.fraction() * 100.0) as usize;
                if percent / 5 != last_percent / 5 {
                    last_percent = percent;
                    println!("  {}% ({}/{})", percent, p.done, p.total);
                }
            }
            translate::Event::Done(o) => {
                println!(
                    "готово: переведено {}, из кэша {}, пропущено {} из {} · осталось английским: {}, нет в ответе: {}, битые маркеры: {}, обрыв перевода: {}, пусто: {}",
                    o.translated,
                    o.cached,
                    o.skipped,
                    o.total,
                    o.untranslated,
                    o.missing,
                    o.broken,
                    o.truncated,
                    o.empty
                );
                if o.book_pages > 0 || o.book_strings > 0 || o.book_misses > 0 {
                    let misses = if o.book_misses > 0 {
                        format!(", без перевода {}", o.book_misses)
                    } else {
                        String::new()
                    };
                    println!(
                        "книги: {} страниц, {} строк{misses}",
                        o.book_pages, o.book_strings
                    );
                }
                if o.quest_keys > 0 || o.quest_strings > 0 || o.quest_misses > 0 {
                    let misses = if o.quest_misses > 0 {
                        format!(", без перевода {}", o.quest_misses)
                    } else {
                        String::new()
                    };
                    println!(
                        "квесты: {} ключей, {} строк{misses}",
                        o.quest_keys, o.quest_strings
                    );
                }
                println!("ресурспак: {}", o.pack_path.display());
                if let Some(report_path) = &o.report_path {
                    println!("отчёт о пропусках: {}", report_path.display());
                }
                finished = true;
                break;
            }
            translate::Event::Failed(err) => anyhow::bail!("ошибка перевода: {err}"),
            translate::Event::Cancelled => anyhow::bail!("перевод отменён"),
            translate::Event::Models(_) | translate::Event::ScanDoneGeneration(_, _) => {}
        }
    }
    if !finished {
        anyhow::bail!("задача завершилась без результата");
    }
    Ok(())
}
