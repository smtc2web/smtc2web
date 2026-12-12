// 版本代号（发行代号）工具。
//
// 用法:
//   node scripts/set-codename.mjs <代号>   （传空串表示不显示代号）
//   node scripts/set-codename.mjs --apply  （把配置中的代号写入全部语言包）
//
// 代号保存在 src-tauri/release-codename.json，是唯一来源。写入语言包有两条路径：
//   1. `pnpm codename:apply` 在前端构建前注入（tauri.conf.json 的 beforeDev/BuildCommand），
//      保证 vite 打包时拿到的是真实代号；
//   2. src-tauri/build.rs 在 cargo 构建时兜底注入（直接跑 cargo build/test 的场景）。
// 因为注入是「一次性替换占位符」，设置新代号后要先把语言包恢复为占位符，
// 下一次构建才会写入新值——这正是本脚本默认模式做的事。
import { readFileSync, writeFileSync, readdirSync, existsSync } from 'node:fs';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PLACEHOLDER = '__RELEASE_CODENAME__';
const CODENAME_LINE = /^(\s*"codename": ).*$/m;

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const codenameFile = join(root, 'src-tauri', 'release-codename.json');
const localesDir = join(root, 'src', 'i18n', 'locales');

const applyMode = process.argv[2] === '--apply';

/** 语言包里的代号行统一改写；用函数式替换，避免代号中的 `$` 被当成替换模式。 */
function rewriteCodenameLine(content, literal) {
  return content.replace(CODENAME_LINE, (_match, prefix) => `${prefix}"${literal}",`);
}

/** JSON 字符串字面量内容（不含首尾引号），转义规则交给 JSON.stringify。 */
function jsonLiteral(value) {
  const quoted = JSON.stringify(value);
  return quoted.slice(1, -1);
}

function readConfiguredCodename() {
  if (!existsSync(codenameFile)) return '';
  try {
    const conf = JSON.parse(readFileSync(codenameFile, 'utf8'));
    return String(conf?.codename ?? '').trim();
  } catch (e) {
    console.error(`解析 ${codenameFile} 失败: ${e.message}`);
    process.exit(1);
  }
}

if (!existsSync(localesDir)) {
  console.error(`找不到语言包目录: ${localesDir}`);
  process.exit(1);
}
const localeFiles = readdirSync(localesDir)
  .filter((name) => name.endsWith('.json'))
  .sort();
if (localeFiles.length === 0) {
  console.error(`语言包目录为空: ${localesDir}`);
  process.exit(1);
}

let literal;
let expected;
if (applyMode) {
  // 注入模式：把配置里的代号写进每个语言包，供紧随其后的前端构建读取。
  const codename = readConfiguredCodename();
  literal = jsonLiteral(codename);
  expected = codename;
} else {
  const codename = (process.argv[2] ?? '').trim();
  if (codename === '') {
    console.log('提示: 未提供代号，将清空版本代号（关于页不显示）。');
  }

  // 1. 写入代号配置文件
  writeFileSync(codenameFile, `${JSON.stringify({ codename }, null, 2)}\n`, 'utf8');

  // 2. 把各语言包中的代号恢复为占位符，交给下一次构建注入
  literal = PLACEHOLDER;
  expected = PLACEHOLDER;
}

const failed = [];
for (const name of localeFiles) {
  const localeFile = join(localesDir, name);
  const locale = readFileSync(localeFile, 'utf8');
  if (!CODENAME_LINE.test(locale)) {
    // 缺字段的语言包直接报出来，而不是静默跳过：否则该语言的代号永远不显示。
    failed.push(`${name}（缺少 about.codename 字段）`);
    continue;
  }

  const updated = rewriteCodenameLine(locale, literal);

  // 3. 校验写回后仍是合法 JSON 且值已生效，避免把语言包写坏
  try {
    const parsed = JSON.parse(updated);
    if (parsed?.about?.codename !== expected) throw new Error('代号未生效');
  } catch (e) {
    failed.push(`${name}（${e.message}）`);
    continue;
  }

  if (updated !== locale) {
    writeFileSync(localeFile, updated, 'utf8');
  }
}

if (failed.length > 0) {
  console.error(`以下语言包处理失败，请检查：\n  ${failed.join('\n  ')}`);
  process.exit(1);
}

if (applyMode) {
  const codename = readConfiguredCodename();
  console.log(
    codename
      ? `已将版本代号「${codename}」写入 ${localeFiles.length} 个语言包。`
      : `版本代号为空，已写入空值（关于页不显示），共 ${localeFiles.length} 个语言包。`
  );
} else {
  const codename = (process.argv[2] ?? '').trim();
  console.log(codename ? `版本代号已设为: ${codename}` : '版本代号已清空');
  console.log(
    `已将 ${localeFiles.length} 个语言包恢复为占位符，下一次运行 pnpm tauri:dev / pnpm tauri:build 时生效。`
  );
}
