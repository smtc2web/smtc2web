// 将已经构建好的 Tauri Linux 二进制打包为 Flatpak 单文件包（.flatpak）。
//
// 用法：
//   pnpm flatpak:build -- --target x86_64-unknown-linux-gnu
//   pnpm flatpak:build -- --arch aarch64 --binary path/to/smtc2web
//
// 依赖：
//   - `flatpak` 与 `flatpak-builder`
//   - `flatpak/com.smtc2web.smtc2web.yml` 中声明的 `org.gnome.Platform` / `org.gnome.Sdk`
//   - 先执行 `pnpm tauri build`（或 `pnpm build` + `cargo build --release`）生成二进制，
//     并确保 `src-tauri/third-party-licenses/` 已生成。
import { spawnSync } from 'node:child_process';
import {
  chmodSync,
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const flatpakDir = join(root, 'flatpak');
const manifestPath = join(flatpakDir, 'com.smtc2web.smtc2web.yml');
const APP_ID = 'com.smtc2web.smtc2web';

function fail(message) {
  console.error(`Error: ${message}`);
  process.exit(1);
}

function parseArgs(argv) {
  const opts = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--') continue;
    if (arg === '-h' || arg === '--help') {
      opts.help = true;
      continue;
    }
    if (!arg.startsWith('--')) {
      fail(`Unrecognized argument: ${arg}`);
    }
    const eq = arg.indexOf('=');
    if (eq !== -1) {
      opts[arg.slice(2, eq)] = arg.slice(eq + 1);
      continue;
    }
    const key = arg.slice(2);
    const next = argv[i + 1];
    if (next === undefined || next.startsWith('--')) {
      opts[key] = true;
    } else {
      opts[key] = next;
      i++;
    }
  }
  return opts;
}

const opts = parseArgs(process.argv.slice(2));
if (opts.help) {
  console.log(`Usage: node scripts/build-flatpak.mjs [options]

Options:
  --target <triple>       Rust target triple (used to locate src-tauri/target/<triple>/release/smtc2web)
  --arch <arch>           Flatpak architecture: x86_64 or aarch64 (inferred from target/host by default)
  --binary <path>         Path to the built smtc2web executable
  --branch <branch>       Flatpak branch (default: stable)
  --output <file>         Output .flatpak file path
  --output-dir <dir>      Output directory (default: flatpak/output)
  --version <version>     Override version (default: read from src-tauri/tauri.conf.json)
  --date <YYYY-MM-DD>     Override metainfo release date (default: today or SOURCE_DATE_EPOCH)
  --keep-work             Keep the temporary build directory for troubleshooting
  --verbose               Show verbose flatpak-builder logs`);
  process.exit(0);
}

if (process.platform !== 'linux') {
  fail('Flatpak can only be built on Linux');
}

const tauriConfig = JSON.parse(readFileSync(join(root, 'src-tauri', 'tauri.conf.json'), 'utf8'));
const packageJson = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
const version = String(opts.version || tauriConfig.version || packageJson.version);

function archFromTarget(target) {
  if (!target) return '';
  if (/^(x86_64|amd64)/.test(target)) return 'x86_64';
  if (/^(aarch64|arm64)/.test(target)) return 'aarch64';
  fail(`Unsupported Rust target: ${target}`);
}

function hostArch() {
  if (process.arch === 'x64') return 'x86_64';
  if (process.arch === 'arm64') return 'aarch64';
  fail(`Unsupported host architecture: ${process.arch}`);
}

const target = String(opts.target || process.env.TARGET || '');
const arch = (() => {
  const raw = String(opts.arch || process.env.FLATPAK_ARCH || archFromTarget(target) || hostArch());
  if (raw === 'x86_64' || raw === 'amd64') return 'x86_64';
  if (raw === 'aarch64' || raw === 'arm64') return 'aarch64';
  fail(`Unsupported Flatpak architecture: ${raw} (only x86_64 / aarch64 are supported)`);
})();

const branch = String(opts.branch || process.env.FLATPAK_BRANCH || 'stable');
const releaseDate = (() => {
  const explicit = opts.date || process.env.SOURCE_DATE_EPOCH;
  if (explicit && /^\d{4}-\d{2}-\d{2}$/.test(String(explicit))) return String(explicit);
  if (explicit && /^\d+$/.test(String(explicit))) {
    return new Date(Number(explicit) * 1000).toISOString().slice(0, 10);
  }
  return new Date().toISOString().slice(0, 10);
})();

const binaryCandidates = [];
if (opts.binary || process.env.FLATPAK_BINARY) {
  binaryCandidates.push(resolve(root, String(opts.binary || process.env.FLATPAK_BINARY)));
}
if (target) {
  binaryCandidates.push(join(root, 'src-tauri', 'target', target, 'release', 'smtc2web'));
}
binaryCandidates.push(join(root, 'src-tauri', 'target', 'release', 'smtc2web'));
const binary = binaryCandidates.find((candidate) => existsSync(candidate));
if (!binary) {
  fail(
    `Built smtc2web binary not found (searched: ${binaryCandidates.join(', ')}).\n` +
      'Run `pnpm tauri build` first, or specify the executable path with --binary.',
  );
}

const licensesDir = join(root, 'src-tauri', 'third-party-licenses');
for (const file of ['index.html', 'npm.html', 'cargo.html']) {
  if (!existsSync(join(licensesDir, file))) {
    fail(`Missing src-tauri/third-party-licenses/${file}; run \`pnpm licenses:generate\` first.`);
  }
}

const iconFiles = [
  ['32x32.png', 'icon-32.png'],
  ['64x64.png', 'icon-64.png'],
  ['128x128.png', 'icon-128.png'],
  ['128x128@2x.png', 'icon-256.png'],
  ['icon.png', 'icon-512.png'],
];
for (const [source] of iconFiles) {
  if (!existsSync(join(root, 'src-tauri', 'icons', source))) {
    fail(`Missing icon file: src-tauri/icons/${source}`);
  }
}

function escapeXml(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');
}

function run(command, args) {
  console.log(`$ ${command} ${args.join(' ')}`);
  const result = spawnSync(command, args, { stdio: 'inherit' });
  if (result.error) {
    if (result.error.code === 'ENOENT') {
      fail(`${command} not found; install the Flatpak build tools first (flatpak / flatpak-builder)`);
    }
    throw result.error;
  }
  if (result.status !== 0) {
    fail(`${command} exited with code ${result.status}`);
  }
}

for (const tool of ['flatpak', 'flatpak-builder']) {
  const probe = spawnSync(tool, ['--version'], { stdio: 'ignore' });
  if (probe.error || probe.status !== 0) {
    fail(`${tool} not found; install the Flatpak build tools first`);
  }
}

const manifestText = readFileSync(manifestPath, 'utf8');
const runtimeVersionMatch = manifestText.match(/^runtime-version:\s*['"]?([^'"\s#]+)['"]?/m);
const runtimeVersion = runtimeVersionMatch ? runtimeVersionMatch[1] : '';
if (
  runtimeVersion &&
  (spawnSync('flatpak', ['info', `org.gnome.Platform//${runtimeVersion}`], { stdio: 'ignore' })
    .status !== 0 ||
    spawnSync('flatpak', ['info', `org.gnome.Sdk//${runtimeVersion}`], { stdio: 'ignore' })
      .status !== 0)
) {
  console.warn(
    `Note: org.gnome.Platform//${runtimeVersion} or org.gnome.Sdk//${runtimeVersion} was not found; ` +
      `the build may fail. You can run:\n` +
      `  flatpak remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo\n` +
      `  flatpak install flathub org.gnome.Platform//${runtimeVersion} org.gnome.Sdk//${runtimeVersion}`,
  );
}

const workDir = mkdtempSync(join(tmpdir(), 'smtc2web-flatpak-'));
const keepWork = Boolean(opts['keep-work']);

try {
  const stageDir = join(workDir, 'src');
  mkdirSync(stageDir, { recursive: true });

  copyFileSync(binary, join(stageDir, 'smtc2web'));
  chmodSync(join(stageDir, 'smtc2web'), 0o755);
  copyFileSync(join(root, 'LICENSE'), join(stageDir, 'LICENSE'));
  cpSync(licensesDir, join(stageDir, 'third-party-licenses'), { recursive: true });
  copyFileSync(
    join(flatpakDir, `${APP_ID}.desktop`),
    join(stageDir, `${APP_ID}.desktop`),
  );

  const metainfo = readFileSync(join(flatpakDir, `${APP_ID}.metainfo.xml`), 'utf8');
  const releasePattern = /(<release\s+version=")[^"]*("\s+date=")[^"]*(")/;
  if (!releasePattern.test(metainfo)) {
    fail(`${APP_ID}.metainfo.xml is missing a <release version="..." date="..."> entry`);
  }
  const stagedMetainfo = metainfo.replace(
    releasePattern,
    `$1${escapeXml(version)}$2${releaseDate}$3`,
  );
  writeFileSync(join(stageDir, `${APP_ID}.metainfo.xml`), stagedMetainfo, 'utf8');

  for (const [source, destination] of iconFiles) {
    copyFileSync(
      join(root, 'src-tauri', 'icons', source),
      join(stageDir, destination),
    );
  }

  copyFileSync(manifestPath, join(stageDir, `${APP_ID}.yml`));

  const buildDir = join(workDir, 'build');
  const repoDir = join(workDir, 'repo');
  const stateDir = join(workDir, 'state');
  const builderArgs = [
    '--force-clean',
    '--disable-rofiles-fuse',
    '--delete-build-dirs',
    '--arch',
    arch,
    '--default-branch',
    branch,
    '--repo',
    repoDir,
    '--state-dir',
    stateDir,
  ];
  if (opts.verbose) builderArgs.push('--verbose');
  builderArgs.push(buildDir, join(stageDir, `${APP_ID}.yml`));
  run('flatpak-builder', builderArgs);

  const outputDir = resolve(
    root,
    String(opts['output-dir'] || process.env.FLATPAK_OUTPUT_DIR || join('flatpak', 'output')),
  );
  const output = opts.output
    ? resolve(root, String(opts.output))
    : join(outputDir, `smtc2web_${version}_${arch}.flatpak`);
  mkdirSync(dirname(output), { recursive: true });
  rmSync(output, { force: true });

  run('flatpak', [
    'build-bundle',
    '--arch',
    arch,
    '--runtime-repo',
    'https://flathub.org/repo/flathub.flatpakrepo',
    repoDir,
    output,
    APP_ID,
    branch,
  ]);

  console.log(`\nFlatpak bundle generated: ${output}`);
  console.log(`Install command: flatpak install --user ${JSON.stringify(output)}`);
} finally {
  if (keepWork) {
    console.log(`Temporary build directory kept: ${workDir}`);
  } else {
    rmSync(workDir, { recursive: true, force: true });
  }
}
