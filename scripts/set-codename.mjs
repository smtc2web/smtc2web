// 设置版本代号（发行代号）。
// 用法: node scripts/set-codename.mjs <代号>   （传空串表示不显示代号）
//
// 代号保存在 src-tauri/release-codename.json，由 src-tauri/build.rs 在编译期
// 注入 src/i18n/locales/*.json 的全部语言包。由于注入是「一次性替换占位符」，
// 这里先把所有语言包恢复为占位符，下一次编译才会写入新代号。
import { readFileSync, writeFileSync, readdirSync, existsSync } from 'node:fs';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PLACEHOLDER = '__RELEASE_CODENAME__';
const CODENAME_LINE = /^(\s*"codename": ).*$/m;

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const codenameFile = join(root, 'src-tauri', 'release-codename.json');
const localesDir = join(root, 'src', 'i18n', 'locales');

const codename = (process.argv[2] ?? '').trim();
if (codename === '') {
  console.log('提示: 未提供代号，将清空版本代号（关于页不显示）。');
}

// 1. 写入代号配置文件
writeFileSync(codenameFile, `${JSON.stringify({ codename }, null, 2)}\n`, 'utf8');

// 2. 把各语言包中的代号恢复为占位符，交给下一次编译注入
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

const failed = [];
for (const name of localeFiles) {
  const localeFile = join(localesDir, name);
  const locale = readFileSync(localeFile, 'utf8');
  if (!CODENAME_LINE.test(locale)) {
    // 缺字段的语言包直接报出来，而不是静默跳过：否则该语言的代号永远不显示。
    failed.push(`${name}（缺少 about.codename 字段）`);
    continue;
  }

  const restored = locale.replace(CODENAME_LINE, `$1"${PLACEHOLDER}",`);

  // 3. 校验写回后仍是合法 JSON 且占位符已生效，避免把语言包写坏
  try {
    const parsed = JSON.parse(restored);
    if (parsed?.about?.codename !== PLACEHOLDER) throw new Error('占位符未生效');
  } catch (e) {
    failed.push(`${name}（${e.message}）`);
    continue;
  }

  writeFileSync(localeFile, restored, 'utf8');
}

if (failed.length > 0) {
  console.error(`以下语言包处理失败，请检查：\n  ${failed.join('\n  ')}`);
  process.exit(1);
}

console.log(codename ? `版本代号已设为: ${codename}` : '版本代号已清空');
console.log(`已将 ${localeFiles.length} 个语言包恢复为占位符，下一次运行 pnpm tauri:dev / pnpm tauri:build 时生效。`);
