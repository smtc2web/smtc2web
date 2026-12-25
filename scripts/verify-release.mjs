// 正式版发布前的版本与内嵌许可证文件检查。
//
// 用法：
//   node scripts/verify-release.mjs v1.0.0
import { existsSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');

function fail(message) {
  console.error(`Error: ${message}`);
  process.exit(1);
}

const tag = process.argv[2];
if (!tag) {
  fail('Usage: node scripts/verify-release.mjs vX.Y.Z');
}
if (!/^v[0-9]+\.[0-9]+\.[0-9]+$/.test(tag)) {
  fail(`Stable release tag must match vX.Y.Z, got: ${tag}`);
}
const version = tag.slice(1);

function readJson(relativePath) {
  const path = join(root, relativePath);
  if (!existsSync(path)) fail(`Missing version source: ${relativePath}`);
  try {
    return JSON.parse(readFileSync(path, 'utf8'));
  } catch (error) {
    fail(`Invalid JSON in ${relativePath}: ${error.message}`);
  }
}

const packageVersion = String(readJson('package.json').version || '');
const tauriConfig = readJson('src-tauri/tauri.conf.json');
const tauriVersion = String(tauriConfig.version || '');

const cargoPath = join(root, 'src-tauri', 'Cargo.toml');
if (!existsSync(cargoPath)) fail('Missing version source: src-tauri/Cargo.toml');
const cargoText = readFileSync(cargoPath, 'utf8');
let inPackageSection = false;
let cargoVersion = '';
for (const line of cargoText.split(/\r?\n/)) {
  if (/^\s*\[/.test(line)) {
    inPackageSection = line.trim() === '[package]';
    continue;
  }
  if (inPackageSection) {
    const match = line.match(/^\s*version\s*=\s*"([^"]+)"/);
    if (match) {
      cargoVersion = match[1];
      break;
    }
  }
}

const versions = [
  ['package.json', packageVersion],
  ['src-tauri/tauri.conf.json', tauriVersion],
  ['src-tauri/Cargo.toml', cargoVersion],
];
for (const [source, value] of versions) {
  if (value !== version) {
    fail(`${source} version is ${JSON.stringify(value)}, expected ${JSON.stringify(version)} for tag ${tag}`);
  }
}

// 这些文件会通过 Tauri resources 和 Flatpak 清单打入安装包，不单独上传。
const requiredLicenseFiles = [
  'LICENSE',
  'src-tauri/third-party-licenses/index.html',
  'src-tauri/third-party-licenses/npm.html',
  'src-tauri/third-party-licenses/cargo.html',
];
for (const relativePath of requiredLicenseFiles) {
  const path = join(root, relativePath);
  if (!existsSync(path) || statSync(path).size === 0) {
    fail(`Missing or empty bundled license file: ${relativePath}`);
  }
}

const resourceSpec = tauriConfig.bundle?.resources;
const resourceEntries = (Array.isArray(resourceSpec) ? resourceSpec : Object.keys(resourceSpec || {})).map(
  (entry) => String(entry).replaceAll('\\', '/').replace(/^\.\.\//, '').replace(/\/+$/, ''),
);
for (const required of ['LICENSE', 'third-party-licenses']) {
  if (!resourceEntries.includes(required)) {
    fail(`Tauri bundle resources do not include ${required}; license files would not be packaged`);
  }
}

console.log(`Release ${tag} version and bundled license files verified.`);
