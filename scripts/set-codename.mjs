// 设置版本代号（发行代号）。
// 用法: node scripts/set-codename.mjs <代号>   （传空串表示不显示代号）
//
// 代号只保存在 src-tauri/release-codename.json，是唯一来源，不写入任何语言包。
// 生效路径：src-tauri/build.rs 在编译期读取它并以环境变量
// SMTC2WEB_RELEASE_CODENAME 注入 Rust 侧，前端通过 get_release_codename 命令在
// 运行时取值。因此改完代号需要重新构建应用（cargo 会因配置变化自动重编译）。
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const codenameFile = join(root, 'src-tauri', 'release-codename.json');

const codename = (process.argv[2] ?? '').trim();
if (codename === '') {
  console.log('Note: no codename provided; clearing the release codename (hidden on the About page).');
}

// 写前先校验现有配置可解析，避免把损坏的文件覆盖掉后无从排查。
if (existsSync(codenameFile)) {
  try {
    JSON.parse(readFileSync(codenameFile, 'utf8'));
  } catch (e) {
    console.error(`Existing ${codenameFile} is not valid JSON; please fix it first: ${e.message}`);
    process.exit(1);
  }
}

writeFileSync(codenameFile, `${JSON.stringify({ codename }, null, 2)}\n`, 'utf8');

console.log(codename ? `Release codename set to: ${codename}` : 'Release codename cleared');
console.log('Rebuild the app (pnpm tauri:dev / pnpm tauri:build) for the change to take effect.');
