// 生成 Release 资产下载量（Shields.io 徽章）与 VirusTotal 检测结果的 Markdown 表格。
//
// 用法：
//   node scripts/release-summary.mjs
//
// 环境变量：
//   RELEASE_ASSETS_JSON      gh release view --json assets 的输出文件
//   VIRUSTOTAL_RESULTS_JSON  scripts/virustotal-scan.mjs 的输出文件（可选）
//   RELEASE_TAG              Release 标签
//   GITHUB_REPOSITORY        owner/repo
import { existsSync, readFileSync } from 'node:fs';

function fail(message) {
  console.error(`Error: ${message}`);
  process.exit(1);
}

const assetsPath = process.env.RELEASE_ASSETS_JSON || '';
const resultsPath = process.env.VIRUSTOTAL_RESULTS_JSON || '';
const tag = process.env.RELEASE_TAG || '';
const repo = process.env.GITHUB_REPOSITORY || '';

if (!assetsPath) fail('Missing RELEASE_ASSETS_JSON');
if (!tag) fail('Missing RELEASE_TAG');
if (!/^[^/]+\/[^/]+$/.test(repo)) fail('Missing or invalid GITHUB_REPOSITORY');
if (!existsSync(assetsPath)) fail(`Release assets JSON not found: ${assetsPath}`);

let release;
try {
  release = JSON.parse(readFileSync(assetsPath, 'utf8'));
} catch (error) {
  fail(`Invalid release assets JSON: ${error.message}`);
}
const assets = Array.isArray(release.assets) ? release.assets : [];

let vtResults = {};
if (resultsPath && existsSync(resultsPath)) {
  try {
    vtResults = JSON.parse(readFileSync(resultsPath, 'utf8')).results || {};
  } catch (error) {
    console.warn(`Warning: failed to parse VirusTotal results: ${error.message}`);
  }
}

const [owner, repoName] = repo.split('/');

function formatSize(bytes) {
  const units = ['B', 'KB', 'MB', 'GB'];
  let value = Number(bytes) || 0;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return unit === 0 ? `${value} B` : `${value.toFixed(2)} ${units[unit]}`;
}

const escapeCell = (text) => String(text).replace(/\|/g, '\\|');

function shieldsAssetUrl(assetName) {
  const path = [owner, repoName, tag, assetName].map(encodeURIComponent).join('/');
  return `https://img.shields.io/github/downloads/${path}?label=downloads&displayAssetName=false`;
}

function shieldsTotalUrl() {
  const path = [owner, repoName, tag].map(encodeURIComponent).join('/');
  return `https://img.shields.io/github/downloads/${path}/total?label=downloads`;
}

function parseDigest(asset) {
  const digest = String(asset.digest || '');
  return digest.startsWith('sha256:') ? digest.slice('sha256:'.length) : '';
}

function shieldsBadgeUrl(label, message, color) {
  return `https://img.shields.io/badge/${encodeURIComponent(label)}-${encodeURIComponent(message)}-${color}?logo=virustotal`;
}

function virustotalBadge(message, color, link) {
  const badge = `![VirusTotal](${shieldsBadgeUrl('VirusTotal', message, color)})`;
  return link ? `[${badge}](${link})` : badge;
}

function virustotalCell(asset) {
  const result = vtResults[asset.name];
  const sha256 = result?.sha256 || parseDigest(asset);
  const fallbackLink = sha256
    ? `https://www.virustotal.com/gui/file/${sha256}/detection`
    : 'https://www.virustotal.com/';
  if (!result) return virustotalBadge('未查询', 'lightgrey', fallbackLink);
  if (result.status === 'clean' || result.status === 'detected') {
    const malicious = Number(result.malicious || 0);
    const suspicious = Number(result.suspicious || 0);
    const flagged = malicious + suspicious;
    const total = Number(result.total || 0);
    const color = malicious > 0 ? 'red' : suspicious > 0 ? 'yellow' : 'brightgreen';
    return virustotalBadge(`${flagged}/${total}`, color, result.link || fallbackLink);
  }
  if (result.status === 'skipped') return virustotalBadge('未配置', 'lightgrey', fallbackLink);
  if (result.status === 'pending') return virustotalBadge('等待分析', 'blue', fallbackLink);
  if (result.status === 'error') return virustotalBadge('查询失败', 'orange', fallbackLink);
  return virustotalBadge('未知', 'lightgrey', fallbackLink);
}

const rows = [...assets].sort(
  (a, b) => Number(b.downloadCount || 0) - Number(a.downloadCount || 0) || a.name.localeCompare(b.name),
);
const totalSize = rows.reduce((sum, asset) => sum + Number(asset.size || 0), 0);

const scannedRows = rows.filter((asset) => {
  const status = vtResults[asset.name]?.status;
  return status === 'clean' || status === 'detected';
});
const flaggedFiles = scannedRows.filter((asset) => {
  const result = vtResults[asset.name];
  return Number(result.malicious || 0) + Number(result.suspicious || 0) > 0;
}).length;

const releaseUrl = `https://github.com/${owner}/${repoName}/releases/tag/${encodeURIComponent(tag)}`;
const unscannedCount = rows.length - scannedRows.length;
let vtSummary;
if (scannedRows.length === 0) {
  vtSummary = virustotalBadge('未查询', 'lightgrey', releaseUrl);
} else if (flaggedFiles > 0) {
  const suffix = unscannedCount > 0 ? `（${unscannedCount} 个未扫描）` : '';
  vtSummary = virustotalBadge(`${flaggedFiles} 个文件有检出${suffix}`, 'red', releaseUrl);
} else {
  const suffix = unscannedCount > 0 ? `（${unscannedCount} 个未扫描）` : '';
  vtSummary = virustotalBadge(`全部未检出${suffix}`, unscannedCount > 0 ? 'yellow' : 'brightgreen', releaseUrl);
}

const lines = [
  `### Release ${tag} 下载统计`,
  '',
  '| 文件 | 大小 | 下载量 | VirusTotal |',
  '| --- | ---: | :---: | --- |',
  ...rows.map(
    (asset) =>
      `| [${escapeCell(asset.name)}](${asset.url}) | ${formatSize(asset.size)} | ![downloads](${shieldsAssetUrl(asset.name)}) | ${virustotalCell(asset)} |`,
  ),
  `| **合计** | **${formatSize(totalSize)}** | ![downloads](${shieldsTotalUrl()}) | ${vtSummary} |`,
];

console.log(lines.join('\n'));
