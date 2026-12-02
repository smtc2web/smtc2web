/**
 * 主题商店 API 客户端
 *
 * 与远程 smtc2web-themes 服务端通信，浏览/搜索/下载主题。
 * 支持同时访问多个商店源：所有请求都接收一个源地址，默认使用官方源。
 * 下载操作通过 Tauri Rust 后端执行，避免 WebView CSP 限制。
 */
import type {
  ThemeList,
  ThemeDetail,
  TagCount,
  ThemeListParams,
} from "@/types/store";
import { hasTauri, tauriInvoke } from "@/utils";

/** 官方主题商店地址 */
export const OFFICIAL_STORE_URL = "https://themes.smtc2web.org";

/** 官方主题商店源 ID */
export const OFFICIAL_STORE_ID = "official";

/**
 * 规范化商店源地址：去掉末尾斜杠，要求使用 HTTPS。
 * 返回 null 表示地址无效。
 */
export function normalizeStoreUrl(input: string): string | null {
  try {
    const url = new URL(input.trim());
    if (url.protocol !== "https:" || !url.hostname) return null;
    url.hash = "";
    url.search = "";
    return url.toString().replace(/\/+$/, "");
  } catch {
    return null;
  }
}

class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
    this.name = "StoreApiError";
  }
}

const REQUEST_TIMEOUT = 20_000;

async function request<T>(
  baseUrl: string,
  path: string,
  init?: RequestInit,
): Promise<T> {
  const url = `${baseUrl.replace(/\/+$/, "")}${path}`;
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT);
  // 同时支持外部取消与超时。
  const externalSignal = init?.signal;
  const onExternalAbort = () => controller.abort();
  externalSignal?.addEventListener("abort", onExternalAbort, { once: true });
  if (externalSignal?.aborted) controller.abort();

  let response: Response;
  try {
    response = await fetch(url, {
      ...init,
      signal: controller.signal,
      headers: {
        accept: "application/json",
        ...init?.headers,
      },
    });
  } catch (e) {
    if (e instanceof Error && e.name === "AbortError") {
      throw new ApiError(0, "请求已取消或超时");
    }
    throw new ApiError(0, `网络请求失败：${e instanceof Error ? e.message : String(e)}`);
  } finally {
    clearTimeout(timer);
    externalSignal?.removeEventListener("abort", onExternalAbort);
  }
  if (!response.ok) {
    const text = await response.text().catch(() => "");
    throw new ApiError(response.status, `请求失败 (${response.status})：${text || response.statusText}`);
  }
  return response.json() as Promise<T>;
}

export const storeApi = {
  /** 获取主题列表（支持搜索、标签、排序、分页） */
  listThemes(
    params: ThemeListParams = {},
    baseUrl: string = OFFICIAL_STORE_URL,
    signal?: AbortSignal,
  ): Promise<ThemeList> {
    const search = new URLSearchParams();
    if (params.q) search.set("q", params.q);
    if (params.tag) search.set("tag", params.tag);
    if (params.sort && params.sort !== "newest") search.set("sort", params.sort);
    if (params.page && params.page > 1) search.set("page", String(params.page));
    const qs = search.toString();
    return request<ThemeList>(baseUrl, `/api/themes${qs ? `?${qs}` : ""}`, { signal });
  },

  /** 获取主题详情（含版本列表） */
  getTheme(
    slug: string,
    baseUrl: string = OFFICIAL_STORE_URL,
    signal?: AbortSignal,
  ): Promise<ThemeDetail> {
    return request<ThemeDetail>(
      baseUrl,
      `/api/themes/${encodeURIComponent(slug)}`,
      { signal },
    );
  },

  /** 获取所有标签及计数 */
  listTags(
    baseUrl: string = OFFICIAL_STORE_URL,
    signal?: AbortSignal,
  ): Promise<{ tags: TagCount[] }> {
    return request<{ tags: TagCount[] }>(baseUrl, "/api/tags", { signal });
  },

  /**
   * 从商店下载并安装主题。
   * 通过 Tauri Rust 后端执行 HTTP 下载 + 本地解压安装，
   * 避免 WebView CSP 对跨域下载的限制。
   */
  async downloadAndInstall(downloadUrl: string, slug: string): Promise<string> {
    if (!hasTauri()) {
      throw new Error("安装主题需要 Tauri 环境");
    }
    return tauriInvoke<string>("download_theme_from_store", {
      downloadUrl,
      slug,
    });
  },
};
