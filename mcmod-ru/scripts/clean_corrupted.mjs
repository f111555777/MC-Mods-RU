#!/usr/bin/env node
// Чистит испорченные записи в library.db и cache/translations.json:
//  * обрывы перевода (хвостовой пробел, потерянные цифры, висячий предлог/пунктуация);
//  * мусор от старой обработки `%`-токенов («50% c% шанс», «в % o футах», «%CУрон»);
//  * записи, не проходящие проверку токенов/перевода.
//
// По умолчанию работает в режиме предпросмотра (dry-run) и ничего не меняет.
// Для применения: node scripts/clean_corrupted.mjs --apply
//
// Требуется Node.js 22+ (встроенный модуль node:sqlite).

import { DatabaseSync } from 'node:sqlite';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const PROMPT_VERSION_DEFAULT = 'v2';

// --- Аргументы -------------------------------------------------------------

function parseArgs(argv) {
  const args = {
    apply: false,
    home: process.env.MCMOD_RU_HOME || '',
    db: '',
    cache: '',
    model: '',
    promptVersion: PROMPT_VERSION_DEFAULT,
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--apply') args.apply = true;
    else if (a === '--help' || a === '-h') args.help = true;
    else if (a === '--home') args.home = argv[++i] || '';
    else if (a === '--db') args.db = argv[++i] || '';
    else if (a === '--cache') args.cache = argv[++i] || '';
    else if (a === '--model') args.model = argv[++i] || '';
    else if (a === '--prompt-version') args.promptVersion = argv[++i] || PROMPT_VERSION_DEFAULT;
    else {
      console.error(`Неизвестный аргумент: ${a}`);
      process.exit(2);
    }
  }
  return args;
}

function usage() {
  console.log(`Использование: node scripts/clean_corrupted.mjs [--apply] [--home <dir>] [--db <path>] [--cache <path>] [--model <model>]

Без --apply только показывает, что будет удалено.
  --home   папка данных mcmod-ru (по умолчанию %APPDATA%/mcmod-ru или MCMOD_RU_HOME)
  --db     путь к library.db (по умолчанию из config.json или <home>/library/library.db)
  --cache  путь к translations.json (по умолчанию <home>/cache/translations.json)
  --model  модель для соли кэша (по умолчанию из config.json)`);
}

// --- Проверки (зеркало src/text.rs и src/providers.rs) ----------------------

const HARD_TOKEN_SRC =
  '(%[A-Z][A-Z0-9_]*%)' +
  "|(%(?:\\d+\\$)?[-+#0',(]*\\d*(?:\\.\\d+)?[sSdoxXeEfgGaA%])" +
  '|(\\$\\{[^}]{0,80}\\})' +
  '|(\\{\\{[^}]{0,80}\\}\\})' +
  '|(\\{[a-z0-9_.]{1,40}\\})' +
  '|(&#[0-9a-fA-F]{6})' +
  '|(\\\\x\\{00a7\\}[0-9a-fk-orA-FK-OR])' +
  '|(\\$\\([^)]{0,60}\\))';
const HARD_TOKEN_RE = new RegExp(HARD_TOKEN_SRC, 'g');
const COLOR_RE = /§[0-9a-fk-orA-FK-OR]/g;
const ARTIFACT_RE =
  /%[A-Za-z]%|%[A-Z][А-Яа-яЁё]|(?:^|[^%])%[ \t]+[A-Za-z](?:[%А-Яа-яЁё]|[ \t]+[А-Яа-яЁё])/;

function tokenMatches(text) {
  HARD_TOKEN_RE.lastIndex = 0;
  return [...text.matchAll(HARD_TOKEN_RE)].map((m) => m[0]);
}

function countOccurrences(haystack, needle) {
  let count = 0;
  let pos = 0;
  while ((pos = haystack.indexOf(needle, pos)) !== -1) {
    count++;
    pos += needle.length;
  }
  return count;
}

function tokensBalanced(source, translated) {
  const all = new Set([...tokenMatches(source), ...tokenMatches(translated)]);
  for (const token of all) {
    if (countOccurrences(source, token) !== countOccurrences(translated, token)) return false;
  }
  return true;
}

function stripTokens(text) {
  HARD_TOKEN_RE.lastIndex = 0;
  return text.replace(HARD_TOKEN_RE, ' ').replace(COLOR_RE, '');
}

function maskTokens(text) {
  HARD_TOKEN_RE.lastIndex = 0;
  return text.replace(HARD_TOKEN_RE, '\uFFFC').replace(COLOR_RE, '');
}

function hasTokenArtifacts(translated) {
  return ARTIFACT_RE.test(translated);
}

function validateTranslation(source, translated) {
  const out = stripTokens(translated);
  const visible = [...out]
    .filter((c) => c !== '[' && c !== ']' && !(c >= '0' && c <= '9'))
    .join('');
  if (visible.trim() === '') return false;
  if (/[\u0400-\u04FF]/.test(out)) return true;
  const chars = [...source];
  const sourceIsBrand =
    /[0-9]/.test(source) ||
    (chars.every((c) => /[A-Z]/.test(c) || !/\p{L}/u.test(c)) && /[A-Za-z]/.test(source));
  if (sourceIsBrand && source === translated) return true;
  return !/[A-Za-z]/.test(source);
}

const NUMBER_STEMS = {
  0: ['нол', 'нул'],
  1: ['один', 'одн', 'перв'],
  2: ['два', 'две', 'двух', 'втор'],
  3: ['три', 'трёх', 'трех', 'трет'],
  4: ['четыр', 'четвер'],
  5: ['пять', 'пят'],
  6: ['шесть', 'шест'],
  7: ['семь', 'сем'],
  8: ['восем', 'восьм'],
  9: ['девять', 'девят'],
};

function numberWordPresent(digit, targetLower) {
  const stems = NUMBER_STEMS[digit];
  return Boolean(stems && stems.some((stem) => targetLower.includes(stem)));
}

function digitRuns(text) {
  return (text.match(/\d+/g) || []).slice().sort();
}

function lastCyrillicWord(translated) {
  const masked = maskTokens(translated).trimEnd();
  const parts = masked.split(/\s+/);
  const token = parts[parts.length - 1] || '';
  if (/^[а-яёА-ЯЁ]+$/.test(token)) return token.toLowerCase();
  return null;
}

function lastEnglishWord(source) {
  const m = source.trimEnd().match(/([A-Za-z]+)[^A-Za-z]*$/);
  return m ? m[1].toLowerCase() : '';
}

const SOURCE_ALLOWS_ENDING = new Map([
  ['with', new Set(['с', 'со'])],
  ['to', new Set(['к', 'ко', 'до', 'в', 'во', 'на', 'для'])],
  ['of', new Set(['из', 'от', 'о', 'об'])],
  ['in', new Set(['в', 'во'])],
  ['on', new Set(['на', 'о', 'об'])],
  ['at', new Set(['в', 'во', 'на', 'у', 'при'])],
  ['by', new Set(['к', 'ко', 'у', 'от', 'на', 'с'])],
  ['for', new Set(['для', 'на', 'за', 'к'])],
  ['from', new Set(['из', 'от', 'с'])],
  ['and', new Set(['и', 'а'])],
  ['or', new Set(['или', 'либо'])],
  ['nor', new Set(['ни', 'и'])],
  ['but', new Set(['но', 'а'])],
  ['as', new Set(['как', 'в'])],
  ['than', new Set(['чем'])],
  ['into', new Set(['в', 'во'])],
  ['onto', new Set(['на'])],
  ['about', new Set(['о', 'об', 'про', 'около'])],
  ['over', new Set(['над', 'за', 'через', 'свыше'])],
  ['under', new Set(['под'])],
  ['between', new Set(['между'])],
  ['through', new Set(['через', 'сквозь'])],
  ['without', new Set(['без'])],
  ['within', new Set(['в', 'внутри'])],
  ['after', new Set(['после'])],
  ['before', new Set(['до', 'перед'])],
  ['during', new Set(['во', 'в', 'при'])],
  ['per', new Set(['в', 'на', 'за'])],
  ['via', new Set(['через'])],
  ['not', new Set(['не'])],
  ['no', new Set(['не', 'ни'])],
  ['except', new Set(['кроме'])],
  ['including', new Set(['включая'])],
  ['out', new Set(['из', 'вне', 'наружу'])],
]);

function sourceAllowsEnding(sourceWord, targetWord) {
  if (sourceWord === 'the') return true;
  const allowed = SOURCE_ALLOWS_ENDING.get(sourceWord);
  return Boolean(allowed && allowed.has(targetWord));
}

const DANGLING_WORDS = new Set(
  'и а но или либо не ни в во на с со от до для из по к ко о об про без через между под над при за у как чем перед около после вокруг вдоль вместо кроме среди ради сквозь согласно благодаря несмотря'.split(
    ' ',
  ),
);

function punctGroup(ch) {
  if (ch === '-' || ch === '—' || ch === '–') return 'dash';
  if (ch === ',') return 'comma';
  if (ch === ';') return 'semicolon';
  if (ch === ':') return 'colon';
  if (ch === '(') return 'lparen';
  if (ch === '[') return 'lbracket';
  if (ch === '{') return 'lbrace';
  return null;
}

function looksTruncated(source, translated) {
  const sourceTailWs = /\s$/.test(source);
  const translatedTailWs = /\s$/.test(translated);
  if (translatedTailWs && !sourceTailWs) return 'space';

  const sourceVisible = stripTokens(source);
  const translatedVisible = stripTokens(translated);
  const targetDigits = digitRuns(translatedVisible);
  const targetLower = translatedVisible.toLowerCase();
  for (const run of digitRuns(sourceVisible)) {
    const pos = targetDigits.indexOf(run);
    if (pos !== -1) {
      targetDigits.splice(pos, 1);
    } else if (!(run.length === 1 && numberWordPresent(run, targetLower))) {
      return 'digits';
    }
  }

  const sourceTrimmed = source.trimEnd();
  const translatedTrimmed = translated.trimEnd();
  const sourceWord = lastEnglishWord(sourceTrimmed);
  const singleSourceWord = sourceTrimmed.trim().split(/\s+/).length === 1;
  const targetWord = lastCyrillicWord(translatedTrimmed);
  if (
    targetWord &&
    DANGLING_WORDS.has(targetWord) &&
    !(singleSourceWord && ['a', 'an', 'the', 'i'].includes(sourceWord)) &&
    !sourceAllowsEnding(sourceWord, targetWord)
  ) {
    return 'dangling';
  }

  const sourcePunct = punctGroup(sourceTrimmed.slice(-1));
  const translatedPunct = punctGroup(translatedTrimmed.slice(-1));
  if (translatedPunct && sourcePunct !== translatedPunct) return 'punct';

  return null;
}

/** Причина, по которой запись библиотеки считается испорченной, или null. */
function corruptionReason(source, target, origin) {
  if (origin === 'manual' || origin === 'retain') return null;
  if (!target || target.trim() === '') return 'empty';
  if (target === source) return 'same';
  if (!tokensBalanced(source, target)) return 'tokens';
  if (hasTokenArtifacts(target)) return 'artifacts';
  if (!validateTranslation(source, target)) return 'untranslated';
  const trunc = looksTruncated(source, target);
  if (trunc) return `truncated:${trunc}`;
  return null;
}

/** Проверка значения кэша по известному исходнику (origin неизвестен). */
function cacheValueReason(source, value) {
  if (!value || value.trim() === '') return 'empty';
  if (value === source) return 'same';
  if (!tokensBalanced(source, value)) return 'tokens';
  if (hasTokenArtifacts(value)) return 'artifacts';
  if (!validateTranslation(source, value)) return 'untranslated';
  const trunc = looksTruncated(source, value);
  if (trunc) return `truncated:${trunc}`;
  return null;
}

// --- Вспомогательное -------------------------------------------------------

function sha256(text) {
  return crypto.createHash('sha256').update(text, 'utf8').digest('hex');
}

function cacheKey(salt, source) {
  const h = crypto.createHash('sha256');
  h.update(salt, 'utf8');
  h.update(Buffer.from([0]));
  h.update(source, 'utf8');
  return h.digest('hex');
}

function timestamp() {
  const d = new Date();
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
}

function uniqueBackup(base) {
  if (!fs.existsSync(base)) return base;
  for (let i = 1; i < 1000; i++) {
    const candidate = `${base}-${i}`;
    if (!fs.existsSync(candidate)) return candidate;
  }
  throw new Error(`не удалось подобрать имя резервной копии для ${base}`);
}

function short(text, max = 86) {
  const s = JSON.stringify(text);
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

function readConfig(home) {
  const configPath = path.join(home, 'config.json');
  try {
    let raw = fs.readFileSync(configPath, 'utf8');
    if (raw.charCodeAt(0) === 0xfeff) raw = raw.slice(1);
    return JSON.parse(raw);
  } catch {
    return {};
  }
}

// --- Основной сценарий -----------------------------------------------------

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    usage();
    return;
  }

  const home =
    args.home ||
    (process.env.APPDATA
      ? path.join(process.env.APPDATA, 'mcmod-ru')
      : path.join(process.env.HOME || '.', '.config', 'mcmod-ru'));
  const config = readConfig(home);
  const dbPath = args.db
    ? path.resolve(args.db)
    : config.library_path && String(config.library_path).trim()
      ? path.resolve(String(config.library_path).trim())
      : path.join(home, 'library', 'library.db');
  const cachePath = args.cache
    ? path.resolve(args.cache)
    : path.join(home, 'cache', 'translations.json');
  const provider = String(config.provider || 'Llama');
  const model =
    args.model ||
    (provider === 'OpenAi'
      ? String(config.openai_model || '').trim()
      : String(config.llama_model || config.ollama_model || '').trim());
  const promptVersion = args.promptVersion || PROMPT_VERSION_DEFAULT;
  const salt = `${model}|${promptVersion}|`;

  console.log(args.apply ? 'Режим: ПРИМЕНЕНИЕ (с резервными копиями)' : 'Режим: предпросмотр (dry-run, ничего не меняется)');
  console.log(`Библиотека: ${dbPath}`);
  console.log(`Кэш:        ${cachePath}`);
  console.log(`Модель:     ${model || '(не определена — проверка кэша по source_hash отключена)'}; соль: ${JSON.stringify(salt)}`);

  if (!fs.existsSync(dbPath)) {
    console.error(`Файл библиотеки не найден: ${dbPath}`);
    process.exit(1);
  }

  // 1. Читаем библиотеку и ищем испорченные записи.
  const db = new DatabaseSync(dbPath, { readOnly: true });
  const globalRows = db
    .prepare('SELECT id, source_text, target_text, origin FROM global_entries')
    .all();
  const modRows = db
    .prepare('SELECT id, source_text, target_text, origin FROM mod_entries')
    .all();
  db.close();

  const globalDelete = [];
  const modDelete = [];
  const reasons = new Map();
  const samples = [];
  const allSources = new Set();

  const note = (scope, reason, source, target) => {
    const key = `${scope}:${reason}`;
    reasons.set(key, (reasons.get(key) || 0) + 1);
    if (samples.length < 40) samples.push({ scope, reason, source, target });
  };

  for (const row of globalRows) {
    allSources.add(row.source_text);
    const reason = corruptionReason(row.source_text, row.target_text, row.origin);
    if (reason) {
      globalDelete.push(row.id);
      note('global', reason, row.source_text, row.target_text);
    }
  }
  for (const row of modRows) {
    allSources.add(row.source_text);
    // mod_entries с origin=mod — копия штатного ru_ru мода, её не трогаем.
    if (!['pack', 'model', 'import'].includes(row.origin)) continue;
    const reason = corruptionReason(row.source_text, row.target_text, row.origin);
    if (reason) {
      modDelete.push(row.id);
      note('mod', reason, row.source_text, row.target_text);
    }
  }

  // 2. Читаем кэш и ищем ключи к удалению.
  let cacheFile = null;
  const cacheDelete = new Map(); // key -> { reason, source?, value }
  const cacheSamples = [];
  if (fs.existsSync(cachePath)) {
    cacheFile = JSON.parse(fs.readFileSync(cachePath, 'utf8'));
    const entries = cacheFile.entries || {};

    if (model) {
      for (const source of allSources) {
        const key = cacheKey(salt, source);
        const value = entries[key];
        if (value === undefined) continue;
        const reason = cacheValueReason(source, value);
        if (reason) {
          cacheDelete.set(key, { reason, source, value });
        }
      }
    }

    // Сироты (другие соли/старые модели): источник неизвестен, но мусор от `%`
    // в значении виден без исходника.
    for (const [key, value] of Object.entries(entries)) {
      if (cacheDelete.has(key)) continue;
      if (hasTokenArtifacts(value)) {
        cacheDelete.set(key, { reason: 'artifacts(value)', value });
      }
    }

    const cacheReasons = new Map();
    for (const info of cacheDelete.values()) {
      cacheReasons.set(info.reason, (cacheReasons.get(info.reason) || 0) + 1);
      if (cacheSamples.length < 15) cacheSamples.push(info);
    }
    console.log(
      `\nКэш: записей ${Object.keys(entries).length}, к удалению ${cacheDelete.size}` +
        (cacheDelete.size ? ` (${[...cacheReasons.entries()].map(([r, n]) => `${r}: ${n}`).join(', ')})` : ''),
    );
    for (const s of cacheSamples) {
      console.log(`  - [${s.reason}] ${s.source ? short(s.source, 55) + ' => ' : ''}${short(s.value, 80)}`);
    }
  } else {
    console.log(`\nКэш не найден: ${cachePath} (пропускаю)`);
  }

  console.log(
    `\nБиблиотека: global ${globalRows.length} → удалить ${globalDelete.length}; mod(pack/model) → удалить ${modDelete.length} из ${modRows.length}`,
  );
  for (const [key, count] of [...reasons.entries()].sort()) {
    console.log(`  ${key}: ${count}`);
  }
  for (const s of samples) {
    console.log(`  - [${s.scope}:${s.reason}] ${short(s.source, 55)} => ${short(s.target, 80)}`);
  }

  if (!args.apply) {
    console.log('\nDry-run: изменения не внесены. Для применения запустите с --apply.');
    return;
  }

  const stamp = timestamp();
  let dbBackup = null;
  let cacheBackup = null;

  // 3. Библиотека: бэкап + удаление в одной транзакции.
  {
    const rw = new DatabaseSync(dbPath);
    rw.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    rw.close();
    dbBackup = uniqueBackup(`${dbPath}.bak-${stamp}`);
    fs.copyFileSync(dbPath, dbBackup);

    const rw2 = new DatabaseSync(dbPath);
    rw2.exec('PRAGMA busy_timeout = 5000');
    rw2.exec('BEGIN IMMEDIATE');
    const delGlobal = rw2.prepare('DELETE FROM global_entries WHERE id = ?');
    for (const id of globalDelete) delGlobal.run(id);
    const delMod = rw2.prepare('DELETE FROM mod_entries WHERE id = ?');
    for (const id of modDelete) delMod.run(id);
    rw2.exec('COMMIT');
    rw2.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    rw2.close();
  }

  // 4. Кэш: бэкап + атомарная перезапись.
  if (cacheFile && cacheDelete.size > 0) {
    cacheBackup = uniqueBackup(`${cachePath}.bak-${stamp}`);
    fs.copyFileSync(cachePath, cacheBackup);
    for (const key of cacheDelete.keys()) delete cacheFile.entries[key];
    const tmp = `${cachePath}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(cacheFile), 'utf8');
    fs.renameSync(tmp, cachePath);
  }

  console.log('\nГотово.');
  console.log(`  Библиотека: удалено ${globalDelete.length} global + ${modDelete.length} mod записей`);
  console.log(`  Резервная копия БД: ${dbBackup}`);
  if (cacheBackup) {
    console.log(`  Кэш: удалено ${cacheDelete.size} записей`);
    console.log(`  Резервная копия кэша: ${cacheBackup}`);
  } else {
    console.log('  Кэш: удалять нечего');
  }
  console.log('  Следующий запуск перевода заново переведёт очищенные строки.');
}

main();
