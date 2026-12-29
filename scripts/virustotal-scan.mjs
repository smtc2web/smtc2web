// 使用 VirusTotal API v3 查询/扫描 Release 资产，并把每个文件的检测结果写入 JSON。
//
// 用法：
//   node scripts/virustotal-scan.mjs
//
// 环境变量：
//   RELEASE_ASSETS_JSON      gh release view --json assets 的输出文件
//   VIRUSTOTAL_RESULTS_JSON  结果 JSON 输出路径
//   VIRUSTOTAL_API_KEY       VirusTotal API key（未配置时跳过扫描并标记为 skipped）
//   RELEASE_TAG              Release 标签（仅用于日志/结果记录）
//   GITHUB_REPOSITORY        owner/repo（下载缺失资产时使用）
//   GH_TOKEN / GITHUB_TOKEN  下载缺失资产时使用
//   RELEASE_ASSETS_DIR       本地资产目录（默认 ./release-assets）
//   VIRUSTOTAL_REQUESTS_PER_MINUTE  每分钟请求上限（默认 4，公共 API 限制）
//   VIRUSTOTAL_POLL_TIMEOUT_MINUTES 等待分析完成的超时时间（默认 20 分钟）
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';

const API_BASE = 'https://www.virustotal.com/api/v3';
const MAX_DIRECT_UPLOAD_BYTES = 32 * 1024 * 1024;
const WINDOW_MS = 60_000;

const assetsPath = process.env.RELEASE_ASSETS_JSON || '';
const resultsPath = process.env.VIRUSTOTAL_RESULTS_JSON || 'virustotal-results.json';
const tag = process.env.RELEASE_TAG || '';
const assetsDir = resolve(process.env.RELEASE_ASSETS_DIR || './release-assets');
const apiKey = (process.env.VIRUSTOTAL_API_KEY || '').trim();
const githubToken = process.env.GH_TOKEN || process.env.GITHUB_TOKEN || '';
const requestsPerMinute = Math.max(1, Number(process.env.VIRUSTOTAL_REQUESTS_PER_MINUTE || 4));
const pollTimeoutMs = Math.max(1, Number(process.env.VIRUSTOTAL_POLL_TIMEOUT_MINUTES || 20)) * 60_000;

const results = {};
const pending = new Map();

function fail(message) {
  console.error(`Error: ${message}`);
  process.exit(1);
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function digestSha256(asset) {
  const digest = String(asset.digest || '');
  return digest.startsWith('sha256:') ? digest.slice('sha256:'.length) : '';
}

function sha256Buffer(buffer) {
  return createHash('sha256').update(buffer).digest('hex');
}

function vtLink(sha256) {
  return sha256 ? `https://www.virustotal.com/gui/file/${sha256}/detection` : 'https://www.virustotal.com/';
}

const requestTimestamps = [];
async function waitForRateLimit() {
  for (;;) {
    const now = Date.now();
    while (requestTimestamps.length > 0 && now - requestTimestamps[0] >= WINDOW_MS) {
      requestTimestamps.shift();
    }
    if (requestTimestamps.length < requestsPerMinute) {
      requestTimestamps.push(now);
      return;
    }
    const waitMs = WINDOW_MS - (now - requestTimestamps[0]) + 50;
    await sleep(Math.max(waitMs, 50));
  }
}

async function readError(res) {
  const text = await res.text().catch(() => '');
  try {
    const json = JSON.parse(text);
    const code = json?.error?.code || '';
    const message = json?.error?.message || '';
    return [code, message].filter(Boolean).join(': ') || text.slice(0, 300);
  } catch {
    return text.slice(0, 300);
  }
}

async function vtRequest(urlOrPath, options = {}, retries = 4) {
  const url = urlOrPath.startsWith('http') ? urlOrPath : API_BASE + urlOrPath;
  for (let attempt = 0; ; attempt++) {
    await waitForRateLimit();
    const res = await fetch(url, {
      ...options,
      headers: { 'x-apikey': apiKey, ...(options.headers || {}) },
    });
    if (res.status !== 429) return res;
    const text = await res.text().catch(() => '');
    let code = '';
    try {
      code = JSON.parse(text)?.error?.code || '';
    } catch {
      // ignore malformed error body
    }
    if (code === 'QuotaExceededError') {
      throw new Error('VirusTotal API quota exceeded');
    }
    if (attempt >= retries) {
      throw new Error(`VirusTotal API rate limited (HTTP 429): ${text.slice(0, 200)}`);
    }
    const retryAfter = Number(res.headers.get('retry-after'));
    const waitSeconds = Number.isFinite(retryAfter) && retryAfter > 0 ? retryAfter : 60;
    console.warn(
      `VirusTotal rate limited (${code || 'TooManyRequestsError'}); waiting ${waitSeconds}s before retry ${attempt + 1}/${retries}`,
    );
    await sleep(waitSeconds * 1000 + 1000);
  }
}

function normalizeStats(stats) {
  const num = (value) => (typeof value === 'number' && Number.isFinite(value) ? value : 0);
  let total = 0;
  for (const value of Object.values(stats || {})) {
    if (typeof value === 'number' && Number.isFinite(value)) total += value;
  }
  return {
    malicious: num(stats?.malicious),
    suspicious: num(stats?.suspicious),
    undetected: num(stats?.undetected),
    harmless: num(stats?.harmless),
    timeout: num(stats?.timeout),
    failure: num(stats?.failure),
    total,
  };
}

function buildResult({ sha256, stats }) {
  const normalized = normalizeStats(stats);
  const flagged = normalized.malicious + normalized.suspicious;
  return {
    status: flagged > 0 ? 'detected' : 'clean',
    sha256: sha256 || '',
    malicious: normalized.malicious,
    suspicious: normalized.suspicious,
    undetected: normalized.undetected,
    harmless: normalized.harmless,
    timeout: normalized.timeout,
    failure: normalized.failure,
    total: normalized.total,
    stats: stats || null,
    link: vtLink(sha256),
  };
}

function resultSummary(result) {
  return `${result.malicious + result.suspicious}/${result.total} detected`;
}

function tryReadLocal(asset, expectedHash) {
  const path = join(assetsDir, asset.name);
  if (!existsSync(path)) return null;
  const buffer = readFileSync(path);
  const sha256 = sha256Buffer(buffer);
  if (expectedHash && sha256 !== expectedHash) {
    console.warn(`Local file ${asset.name} does not match release digest; re-downloading from GitHub`);
    return null;
  }
  return { buffer, sha256 };
}

async function downloadAsset(asset) {
  const url = asset.apiUrl || asset.url;
  if (!url) throw new Error('Release asset has no download URL');
  const headers = { Accept: 'application/octet-stream' };
  if (githubToken) headers.Authorization = `Bearer ${githubToken}`;
  const res = await fetch(url, {
    headers,
    redirect: 'follow',
    signal: AbortSignal.timeout(10 * 60_000),
  });
  if (!res.ok) {
    const detail = await res.text().catch(() => '');
    throw new Error(`Download failed with HTTP ${res.status}: ${detail.slice(0, 200)}`);
  }
  const buffer = Buffer.from(await res.arrayBuffer());
  return { buffer, sha256: sha256Buffer(buffer) };
}

async function postFile(url, buffer, fileName) {
  const form = new FormData();
  form.append('file', new Blob([buffer]), fileName);
  const res = await vtRequest(url, { method: 'POST', body: form });
  if (!res.ok) {
    throw new Error(`VirusTotal upload failed (HTTP ${res.status}): ${await readError(res)}`);
  }
  const payload = await res.json();
  const analysisId = payload?.data?.id;
  if (!analysisId) throw new Error('VirusTotal upload response did not contain an analysis id');
  return analysisId;
}

async function uploadFile(buffer, fileName) {
  if (buffer.length <= MAX_DIRECT_UPLOAD_BYTES) {
    return postFile(`${API_BASE}/files`, buffer, fileName);
  }
  const res = await vtRequest('/files/upload_url');
  if (!res.ok) {
    throw new Error(`VirusTotal upload_url request failed (HTTP ${res.status}): ${await readError(res)}`);
  }
  const payload = await res.json();
  const uploadUrl = payload?.data;
  if (!uploadUrl) throw new Error('VirusTotal upload_url response did not contain a URL');
  return postFile(uploadUrl, buffer, fileName);
}

async function processAsset(asset) {
  const name = asset.name;
  let sha256 = digestSha256(asset);
  let buffer = null;

  if (!sha256) {
    const local = tryReadLocal(asset, '');
    if (local) {
      sha256 = local.sha256;
      buffer = local.buffer;
    } else {
      const downloaded = await downloadAsset(asset);
      sha256 = downloaded.sha256;
      buffer = downloaded.buffer;
    }
  }

  const lookup = await vtRequest(`/files/${sha256}`);
  if (lookup.ok) {
    const payload = await lookup.json();
    const attributes = payload?.data?.attributes || {};
    if (attributes.last_analysis_stats) {
      const resolvedSha256 = attributes.sha256 || sha256;
      results[name] = buildResult({ sha256: resolvedSha256, stats: attributes.last_analysis_stats });
      console.log(`${name}: VirusTotal report found (${resultSummary(results[name])})`);
      return;
    }
  } else if (lookup.status === 404) {
    await lookup.text().catch(() => {});
  } else {
    throw new Error(`VirusTotal file lookup failed (HTTP ${lookup.status}): ${await readError(lookup)}`);
  }

  if (!buffer) {
    const local = tryReadLocal(asset, sha256);
    if (local) {
      buffer = local.buffer;
    } else {
      const downloaded = await downloadAsset(asset);
      if (downloaded.sha256 !== sha256) {
        throw new Error(`Downloaded asset hash mismatch: expected ${sha256}, got ${downloaded.sha256}`);
      }
      buffer = downloaded.buffer;
    }
  }

  const analysisId = await uploadFile(buffer, name);
  pending.set(analysisId, { name, sha256 });
  console.log(`${name}: uploaded to VirusTotal, waiting for analysis`);
}

async function pollPending() {
  const deadline = Date.now() + pollTimeoutMs;
  while (pending.size > 0) {
    if (Date.now() >= deadline) {
      for (const info of pending.values()) {
        console.warn(`::warning::VirusTotal analysis timed out for ${info.name}`);
        results[info.name] = { status: 'pending', sha256: info.sha256, link: vtLink(info.sha256) };
      }
      pending.clear();
      break;
    }

    for (const [analysisId, info] of [...pending]) {
      try {
        const res = await vtRequest(`/analyses/${encodeURIComponent(analysisId)}`);
        if (!res.ok) {
          throw new Error(`VirusTotal analysis lookup failed (HTTP ${res.status}): ${await readError(res)}`);
        }
        const payload = await res.json();
        const attributes = payload?.data?.attributes || {};
        if (attributes.status === 'completed') {
          results[info.name] = buildResult({ sha256: info.sha256, stats: attributes.stats });
          console.log(`${info.name}: VirusTotal analysis completed (${resultSummary(results[info.name])})`);
          pending.delete(analysisId);
        } else {
          console.log(`${info.name}: VirusTotal analysis status: ${attributes.status || 'unknown'}`);
        }
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        console.warn(`::warning::VirusTotal analysis failed for ${info.name}: ${message}`);
        results[info.name] = { status: 'error', sha256: info.sha256, error: message, link: vtLink(info.sha256) };
        pending.delete(analysisId);
      }
    }

    if (pending.size > 0) await sleep(5_000);
  }
}

function writeResults() {
  mkdirSync(dirname(resolve(resultsPath)), { recursive: true });
  writeFileSync(
    resultsPath,
    JSON.stringify(
      {
        generatedAt: new Date().toISOString(),
        tag,
        apiKeyConfigured: Boolean(apiKey),
        results,
      },
      null,
      2,
    ),
  );
}

async function main() {
  if (!assetsPath) fail('Missing RELEASE_ASSETS_JSON');
  if (!existsSync(assetsPath)) fail(`Release assets JSON not found: ${assetsPath}`);
  let release;
  try {
    release = JSON.parse(readFileSync(assetsPath, 'utf8'));
  } catch (error) {
    fail(`Invalid release assets JSON: ${error.message}`);
  }
  const assets = Array.isArray(release.assets) ? release.assets : [];

  if (!apiKey) {
    console.warn('::warning::VIRUSTOTAL_API_KEY secret is not configured; skipping VirusTotal scan');
    for (const asset of assets) {
      const sha256 = digestSha256(asset);
      results[asset.name] = { status: 'skipped', sha256, link: vtLink(sha256) };
    }
    return;
  }

  console.log(`Scanning ${assets.length} release assets with VirusTotal (${requestsPerMinute} requests/min)...`);
  for (const asset of assets) {
    try {
      await processAsset(asset);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      console.warn(`::warning::VirusTotal scan failed for ${asset.name}: ${message}`);
      const sha256 = digestSha256(asset);
      results[asset.name] = { status: 'error', sha256, error: message, link: vtLink(sha256) };
    }
  }
  await pollPending();
}

try {
  await main();
} finally {
  writeResults();
  console.log(`VirusTotal results written to ${resultsPath}`);
}
