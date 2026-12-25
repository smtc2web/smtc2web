// 将两个架构的 Flatpak 单文件包导入共享的 OSTree 仓库，更新稳定分支并生成客户端配置。
//
// 用法：
//   node scripts/publish-flatpak-repo.mjs \
//     --repo /path/to/repo-state \
//     --bundle smtc2web_1.0.0_x86_64.flatpak \
//     --bundle smtc2web_1.0.0_aarch64.flatpak \
//     --version 1.0.0 \
//     --repo-url https://download.smtc2web.org/flatpak/repo/ \
//     --gpg-key-id <fingerprint> \
//     --gpg-homedir /path/to/gnupg \
//     --public-key-file /path/to/flatpak-repo-public.gpg \
//     --output-dir /path/to/remote-files
//
// 依赖：flatpak、ostree、flatpak-builder（仅用于本地构建 Flatpak 包时）。
// 仓库状态由调用方从 R2 恢复并在成功后同步回去；本脚本不访问网络。
import { spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const APP_ID = 'com.smtc2web.smtc2web';
const VERSION_MARKER = 'smtc2web-version';

function fail(message) {
  console.error(`Error: ${message}`);
  process.exit(1);
}

function parseArgs(argv) {
  const opts = { bundle: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--') continue;
    if (arg === '-h' || arg === '--help') {
      opts.help = true;
      continue;
    }
    if (!arg.startsWith('--')) fail(`Unrecognized argument: ${arg}`);
    const eq = arg.indexOf('=');
    let key;
    let value;
    if (eq !== -1) {
      key = arg.slice(2, eq);
      value = arg.slice(eq + 1);
    } else {
      key = arg.slice(2);
      const next = argv[i + 1];
      if (next === undefined || next.startsWith('--')) fail(`Missing value for --${key}`);
      value = next;
      i++;
    }
    if (key === 'bundle') opts.bundle.push(value);
    else opts[key] = value;
  }
  return opts;
}

const opts = parseArgs(process.argv.slice(2));
if (opts.help) {
  console.log(`Usage: node scripts/publish-flatpak-repo.mjs [options]

Options:
  --repo <dir>             OSTree repository working directory (may be empty on first run)
  --bundle <file>          Flatpak bundle; repeat for x86_64 and aarch64
  --version <version>      Plain stable version, for example 1.0.0
  --repo-url <url>         Public repository URL
  --gpg-key-id <id>        GPG key used to sign the repository summary
  --gpg-homedir <dir>      GNUPGHOME containing the signing key
  --public-key-file <file> Binary OpenPGP public key (gpg --export)
  --output-dir <dir>       Directory for .flatpakref and .flatpakrepo
  --branch <branch>        Flatpak branch (default: stable)
  --title <title>          Repository title (default: smtc2web)
  --comment <text>         Repository comment
  --homepage <url>         Project homepage`);
  process.exit(0);
}

const version = String(opts.version || '');
if (!/^[0-9]+\.[0-9]+\.[0-9]+$/.test(version)) {
  fail(`Stable version must match X.Y.Z, got: ${version || '(empty)'}`);
}
const branch = String(opts.branch || 'stable');
if (!/^[A-Za-z0-9._-]+$/.test(branch)) fail(`Invalid Flatpak branch: ${branch}`);
if (!opts.repo) fail('--repo is required');
if (!opts['repo-url']) fail('--repo-url is required');
if (!opts['gpg-key-id']) fail('--gpg-key-id is required');
if (!opts['public-key-file']) fail('--public-key-file is required');

const repoDir = resolve(root, String(opts.repo));
const outputDir = resolve(root, String(opts['output-dir'] || join('flatpak', 'output', 'remote')));
const repoUrl = String(opts['repo-url']).replace(/\/+$/, '') + '/';
const keyId = String(opts['gpg-key-id']);
const gpgHomedir = opts['gpg-homedir'] ? resolve(root, String(opts['gpg-homedir'])) : '';
const publicKeyPath = resolve(root, String(opts['public-key-file']));
const title = String(opts.title || 'smtc2web');
const comment = String(opts.comment || 'Pipe now-playing media into OBS');
const homepage = String(opts.homepage || 'https://smtc2web.org/');

if (!existsSync(publicKeyPath)) fail(`Public key file not found: ${publicKeyPath}`);
const publicKey = readFileSync(publicKeyPath);
if (publicKey.length === 0 || publicKey.subarray(0, 10).toString() === '-----BEGIN') {
  fail('--public-key-file must contain a binary OpenPGP public key (export with gpg --export)');
}

function parseVersion(value) {
  const match = String(value).trim().match(/^([0-9]+)\.([0-9]+)\.([0-9]+)$/);
  return match ? match.slice(1).map(Number) : null;
}

function compareVersions(a, b) {
  for (let i = 0; i < 3; i++) {
    if (a[i] !== b[i]) return a[i] - b[i];
  }
  return 0;
}

function run(command, args) {
  console.log(`$ ${command} ${args.join(' ')}`);
  const result = spawnSync(command, args, { stdio: 'inherit' });
  if (result.error) {
    if (result.error.code === 'ENOENT') fail(`${command} not found; install flatpak and ostree first`);
    throw result.error;
  }
  if (result.status !== 0) fail(`${command} exited with code ${result.status}`);
}

if (!opts.bundle || opts.bundle.length === 0) fail('At least two --bundle values are required');
const bundlesByArch = new Map();
const expectedBundleName = new RegExp(`^smtc2web_${version.replaceAll('.', '\\.')}_(x86_64|aarch64)\\.flatpak$`);
for (const rawBundle of opts.bundle) {
  const bundle = resolve(root, String(rawBundle));
  if (!existsSync(bundle)) fail(`Flatpak bundle not found: ${bundle}`);
  const match = basename(bundle).match(expectedBundleName);
  if (!match) {
    fail(`Unexpected Flatpak bundle name: ${basename(bundle)} (expected smtc2web_${version}_<arch>.flatpak)`);
  }
  const arch = match[1];
  if (bundlesByArch.has(arch)) fail(`Duplicate Flatpak bundle for ${arch}`);
  bundlesByArch.set(arch, bundle);
}
for (const arch of ['x86_64', 'aarch64']) {
  if (!bundlesByArch.has(arch)) fail(`Missing Flatpak bundle for ${arch}`);
}

mkdirSync(repoDir, { recursive: true });
const markerPath = join(repoDir, VERSION_MARKER);
if (existsSync(markerPath)) {
  const currentVersion = parseVersion(readFileSync(markerPath, 'utf8'));
  if (!currentVersion) fail(`Invalid version marker in repository: ${markerPath}`);
  if (compareVersions(parseVersion(version), currentVersion) < 0) {
    fail(
      `Refusing to downgrade Flatpak repository from ${currentVersion.join('.')} to ${version}; ` +
        'stable releases must be published in increasing version order',
    );
  }
}

const repoInitialized = existsSync(join(repoDir, 'objects'));
if (!repoInitialized) {
  if (existsSync(repoDir) && readdirSync(repoDir).length > 0 && !existsSync(join(repoDir, VERSION_MARKER))) {
    fail(`Repository directory is not empty and does not look like an OSTree repository: ${repoDir}`);
  }
  run('ostree', ['init', `--repo=${repoDir}`, '--mode=archive']);
}
// ostree init 不创建 remotes/mirrors 目录，flatpak build-update-repo 在生成增量时会读取 refs/remotes。
mkdirSync(join(repoDir, 'refs', 'remotes'), { recursive: true });
mkdirSync(join(repoDir, 'refs', 'mirrors'), { recursive: true });

for (const arch of ['x86_64', 'aarch64']) {
  const importArgs = [
    'build-import-bundle',
    '--no-update-summary',
    '--no-summary-index',
    `--gpg-sign=${keyId}`,
  ];
  if (gpgHomedir) importArgs.push(`--gpg-homedir=${gpgHomedir}`);
  importArgs.push(repoDir, bundlesByArch.get(arch));
  run('flatpak', importArgs);
}

const updateArgs = [
  'build-update-repo',
  `--title=${title}`,
  `--comment=${comment}`,
  `--description=${title} stable release repository`,
  `--homepage=${homepage}`,
  `--default-branch=${branch}`,
  '--generate-static-deltas',
  '--gpg-sign=' + keyId,
  '--no-summary-index',
];
if (gpgHomedir) updateArgs.push(`--gpg-homedir=${gpgHomedir}`);
updateArgs.push(repoDir);
run('flatpak', updateArgs);

for (const file of ['summary', 'summary.sig']) {
  if (!existsSync(join(repoDir, file))) fail(`Flatpak repository is missing ${file}`);
}
for (const arch of ['x86_64', 'aarch64']) {
  const refPath = join(repoDir, 'refs', 'heads', 'app', APP_ID, arch, branch);
  if (!existsSync(refPath)) fail(`Flatpak repository is missing ref for ${arch}/${branch}`);
}

writeFileSync(markerPath, `${version}\n`);

const encodedPublicKey = publicKey.toString('base64');
const flatpakRef = [
  '[Flatpak Ref]',
  `Title=${title}`,
  `Name=${APP_ID}`,
  `Branch=${branch}`,
  `Url=${repoUrl}`,
  'SuggestRemoteName=smtc2web',
  'IsRuntime=false',
  `GPGKey=${encodedPublicKey}`,
  'RuntimeRepo=https://flathub.org/repo/flathub.flatpakrepo',
  '',
].join('\n');
const flatpakRepo = [
  '[Flatpak Repo]',
  `Title=${title}`,
  `Url=${repoUrl}`,
  `Homepage=${homepage}`,
  `Comment=${comment}`,
  `Description=${title} stable release repository`,
  `GPGKey=${encodedPublicKey}`,
  '',
].join('\n');

mkdirSync(outputDir, { recursive: true });
const refPath = join(outputDir, `${APP_ID}.flatpakref`);
const repoFilePath = join(outputDir, `${APP_ID}.flatpakrepo`);
writeFileSync(refPath, flatpakRef);
writeFileSync(repoFilePath, flatpakRepo);

console.log(`\nFlatpak repository updated: ${repoDir}`);
console.log(`Version marker: ${version}`);
console.log(`Flatpak ref: ${refPath}`);
console.log(`Flatpak repo file: ${repoFilePath}`);
