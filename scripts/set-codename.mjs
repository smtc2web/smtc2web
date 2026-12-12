// 设置版本代号（发行代号）。
// 用法: node scripts/set-codename.mjs <代号>   （传空串表示不显示代号）
//
// 代号保存在 src-tauri/release-codename.json，由 src-tauri/build.rs 在编译期
// 注入 src/i18n/locales/zh-CN.json。由于注入是「一次性替换占位符」，这里先把
// 语言包恢复为占位符，下一次编译才会写入新代号。
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PLACEHOLDER = '__RELEASE_CODENAME__';
const CODENAME_LINE = /^(\s*"codename": ).*$/m;

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const codenameFile = join(root, 'src-tauri', 'release-codename.json');
const localeFile = join(root, 'src', 'i18n', 'locales', 'zh-CN.json');

const codename = (process.argv[2] ?? '').trim();
if (codename === '') {
  console.log('提示: 未提供代号，将清空版本代号（关于页不显示）。');
}

// 1. 写入代号配置文件
writeFileSync(codenameFile, `${JSON.stringify({ codename }, null, 2)}\n`, 'utf8');

// 2. 把语言包中的代号恢复为占位符，交给下一次编译注入
if (!existsSync(localeFile)) {
  console.error(`找不到语言包: ${localeFile}`);
  process.exit(1);
}
const locale = readFileSync(localeFile, 'utf8');
if (!CODENAME_LINE.test(locale)) {
  console.error('语言包中缺少 about.codename 字段，请检查 src/i18n/locales/zh-CN.json');
  process.exit(1);
}
const restored = locale.replace(CODENAME_LINE, `$1"${PLACEHOLDER}",`);
writeFileSync(localeFile, restored, 'utf8');

// 3. 校验写回的 JSON 仍然合法，避免把语言包写坏
try {
  const parsed = JSON.parse(restored);
  if (parsed?.about?.codename !== PLACEHOLDER) throw new Error('占位符未生效');
} catch (e) {
  console.error(`语言包写入后校验失败: ${e.message}`);
  process.exit(1);
}

console.log(codename ? `版本代号已设为: ${codename}` : '版本代号已清空');
console.log('下一次运行 pnpm tauri:dev / pnpm tauri:build 时生效。');
