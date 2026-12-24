/**
 * 主题商店 Pinia Store
 *
 * 管理远程主题商店的浏览、搜索、标签筛选、排序、分页和安装状态。
 * 支持同时聚合多个商店源：列表、标签与详情都会标注来源。
 */
import { defineStore } from "pinia";
import { ref, shallowRef, reactive } from "vue";
import { storeApi } from "@/api/store";
import { useStoreSources } from "@/stores/storeSources";
import type {
  ThemeSummary,
  ThemeDetail,
  TagCount,
  ThemeListParams,
  StoreSource,
} from "@/types/store";

/** 聚合多个源后，前端自行分页时每页的数量 */
const PAGE_SIZE = 20;
/** 单个商店源最多抓取的页数，避免异常服务端返回巨大 total_pages 时失控 */
const MAX_SOURCE_PAGES = 30;

const ALL_SOURCES = "all";

function isThemeLike(value: unknown): value is ThemeSummary {
  return Boolean(value) && typeof value === "object" && typeof (value as ThemeSummary).slug === "string";
}

/** 只保留 http/https 链接，避免自定义源注入 javascript: 等危险协议。 */
function safeHttpUrl(value: unknown): string {
  if (typeof value !== "string" || !value) return "";
  try {
    const url = new URL(value);
    return url.protocol === "https:" || url.protocol === "http:" ? value : "";
  } catch {
    return "";
  }
}

/** 防御性归一化：自定义源可能返回缺失字段的数据。 */
function normalizeTheme(raw: ThemeSummary): ThemeSummary {
  return {
    ...raw,
    name: raw.name || raw.slug,
    description: raw.description || "",
    tags: Array.isArray(raw.tags) ? raw.tags : [],
    author:
      raw.author && typeof raw.author === "object"
        ? {
            login: raw.author.login || "",
            avatar_url: raw.author.avatar_url || "",
          }
        : { login: "", avatar_url: "" },
    version: raw.version || "",
    downloads: Number.isFinite(raw.downloads) ? raw.downloads : 0,
    screenshot_url: safeHttpUrl(raw.screenshot_url),
    download_url: safeHttpUrl(raw.download_url),
    repo_url: safeHttpUrl(raw.repo_url),
    page_url: safeHttpUrl(raw.page_url),
    updated_at: raw.updated_at || raw.created_at || "",
    created_at: raw.created_at || "",
  };
}

function compareThemes(sort: string) {
  return (a: ThemeSummary, b: ThemeSummary): number => {
    if (sort === "popular") return b.downloads - a.downloads;
    if (sort === "name") return a.name.localeCompare(b.name);
    const aTime = Date.parse(a.updated_at) || 0;
    const bTime = Date.parse(b.updated_at) || 0;
    return bTime - aTime;
  };
}

export const useThemeStorePage = defineStore("themeStorePage", () => {
  const sourceStore = useStoreSources();

  /* ---------- 列表状态 ---------- */
  // 列表/详情都是整体替换，不需要深层响应式代理。
  const themes = shallowRef<ThemeSummary[]>([]);
  const total = ref(0);
  const page = ref(1);
  const totalPages = ref(1);
  const loading = ref(false);
  const errorMsg = ref("");
  /** 当前选中的商店源 ID，"all" 表示聚合全部源 */
  const sourceFilter = ref<string>(ALL_SOURCES);

  /* ---------- 搜索 / 筛选 ---------- */
  const filters = reactive<ThemeListParams>({
    q: "",
    tag: "",
    sort: "newest",
  });

  /* ---------- 标签 ---------- */
  const tags = shallowRef<TagCount[]>([]);

  /* ---------- 详情弹窗 ---------- */
  const selectedSlug = ref<string | null>(null);
  const selectedSourceId = ref<string | null>(null);
  const detail = shallowRef<ThemeDetail | null>(null);
  const detailLoading = ref(false);
  const detailError = ref("");

  /* ---------- 安装状态 ---------- */
  const installing = ref<Record<string, boolean>>({});

  // 离开页面时递增，丢弃仍在途的请求结果，避免旧数据被重新写回
  // 已经释放的 store 里（否则会一直持有列表和详情）。
  let listRequest = 0;
  let detailRequest = 0;
  let tagsRequest = 0;
  let listController: AbortController | null = null;
  let detailController: AbortController | null = null;
  let tagsController: AbortController | null = null;
  // 聚合结果缓存：翻页时无需重新请求所有商店源。
  let cachedKey = "";
  let cachedThemes: ThemeSummary[] = [];

  function installKey(theme: ThemeSummary): string {
    return `${theme.source_id ?? "official"}:${theme.slug}`;
  }

  function activeSources(): StoreSource[] {
    if (sourceFilter.value === ALL_SOURCES) return sourceStore.sources;
    const selected = sourceStore.getSource(sourceFilter.value);
    return selected ? [selected] : sourceStore.sources;
  }

  function sourceName(source: StoreSource): string {
    return source.name || source.url;
  }

  /** 拉取单个源在当前筛选条件下的全部主题。 */
  async function fetchSourceThemes(
    source: StoreSource,
    signal: AbortSignal,
  ): Promise<ThemeSummary[]> {
    const first = await storeApi.listThemes(
      { ...filters, page: 1 },
      source.url,
      signal,
    );
    if (!Array.isArray(first.themes)) return [];

    const collected = [...first.themes];
    const totalPagesForSource = Math.min(
      Math.max(1, Number(first.total_pages) || 1),
      MAX_SOURCE_PAGES,
    );
    for (let p = 2; p <= totalPagesForSource; p++) {
      if (signal.aborted) break;
      const data = await storeApi.listThemes(
        { ...filters, page: p },
        source.url,
        signal,
      );
      if (Array.isArray(data.themes)) collected.push(...data.themes);
    }

    return collected
      .filter(isThemeLike)
      .map((theme) => ({
        ...normalizeTheme(theme),
        source_id: source.id,
        source_name: sourceName(source),
      }));
  }

  /* ---------- 列表操作 ---------- */

  function applyPage() {
    total.value = cachedThemes.length;
    totalPages.value = Math.max(1, Math.ceil(cachedThemes.length / PAGE_SIZE));
    page.value = Math.max(1, Math.min(page.value, totalPages.value));
    const start = (page.value - 1) * PAGE_SIZE;
    themes.value = cachedThemes.slice(start, start + PAGE_SIZE);
  }

  async function loadThemes() {
    const targets = activeSources();
    const cacheKey = JSON.stringify({
      q: filters.q,
      tag: filters.tag,
      sort: filters.sort,
      sources: targets.map((source) => [source.id, source.url]),
    });

    // 仅翻页时复用上一次的聚合结果。
    if (cacheKey === cachedKey) {
      applyPage();
      return;
    }

    const request = ++listRequest;
    listController?.abort();
    const controller = new AbortController();
    listController = controller;

    loading.value = true;
    errorMsg.value = "";

    try {
      const results = await Promise.allSettled(
        targets.map((source) => fetchSourceThemes(source, controller.signal)),
      );
      if (request !== listRequest) return;

      const merged: ThemeSummary[] = [];
      const errors: string[] = [];
      results.forEach((result, index) => {
        if (result.status === "fulfilled") {
          merged.push(...result.value);
        } else {
          errors.push(
            `${sourceName(targets[index])}: ${
              result.reason instanceof Error
                ? result.reason.message
                : String(result.reason)
            }`,
          );
        }
      });

      // 部分源失败时仍展示已取回的主题，并提示失败的源。
      if (errors.length) errorMsg.value = errors.join("；");

      merged.sort(compareThemes(filters.sort ?? "newest"));
      cachedThemes = merged;
      // 全部失败时不缓存，方便用户下次操作时重试。
      cachedKey = merged.length || !errors.length ? cacheKey : "";
      applyPage();
    } catch (e) {
      if (request !== listRequest) return;
      if (e instanceof Error && e.name === "AbortError") return;
      errorMsg.value = e instanceof Error ? e.message : "加载主题列表失败";
    } finally {
      if (request === listRequest) loading.value = false;
    }
  }

  async function loadTags() {
    const request = ++tagsRequest;
    tagsController?.abort();
    const controller = new AbortController();
    tagsController = controller;

    try {
      const results = await Promise.allSettled(
        activeSources().map((source) =>
          storeApi.listTags(source.url, controller.signal),
        ),
      );
      if (request !== tagsRequest) return;

      const merged = new Map<string, number>();
      for (const result of results) {
        if (result.status !== "fulfilled") continue;
        if (!Array.isArray(result.value.tags)) continue;
        for (const item of result.value.tags) {
          if (!item || typeof item.tag !== "string") continue;
          const count = Number(item.count) || 0;
          merged.set(item.tag, (merged.get(item.tag) ?? 0) + count);
        }
      }
      tags.value = [...merged.entries()]
        .map(([tag, count]) => ({ tag, count }))
        .sort((a, b) => b.count - a.count || a.tag.localeCompare(b.tag));
    } catch {
      /* 标签加载失败不影响列表 */
    }
  }

  function search(query: string) {
    filters.q = query.trim();
    page.value = 1;
  }

  function setTag(tag: string) {
    filters.tag = filters.tag === tag ? "" : tag;
    page.value = 1;
  }

  function setSort(sort: string) {
    filters.sort = sort;
    page.value = 1;
  }

  function setPage(p: number) {
    page.value = Math.max(1, Math.min(p, totalPages.value));
  }

  function setSourceFilter(id: string) {
    if (sourceFilter.value === id) return;
    sourceFilter.value = id;
    page.value = 1;
  }

  /* ---------- 详情操作 ---------- */

  async function loadDetail(slug: string, sourceId?: string | null) {
    const request = ++detailRequest;
    detailController?.abort();
    const controller = new AbortController();
    detailController = controller;

    const source =
      sourceStore.getSource(sourceId ?? undefined) ??
      sourceStore.getSource(sourceFilter.value) ??
      sourceStore.sources[0];

    selectedSlug.value = slug;
    selectedSourceId.value = source?.id ?? null;
    detailLoading.value = true;
    detailError.value = "";
    detail.value = null;

    if (!source) {
      detailLoading.value = false;
      detailError.value = "未找到商店源";
      return;
    }

    try {
      const data = await storeApi.getTheme(slug, source.url, controller.signal);
      if (request !== detailRequest) return;
      if (!data?.theme) throw new Error("主题详情格式无效");
      detail.value = {
        ...data,
        theme: {
          ...normalizeTheme(data.theme),
          source_id: source.id,
          source_name: sourceName(source),
        },
      };
    } catch (e) {
      if (request !== detailRequest) return;
      if (e instanceof Error && e.name === "AbortError") return;
      detailError.value = e instanceof Error ? e.message : "加载主题详情失败";
    } finally {
      if (request === detailRequest) detailLoading.value = false;
    }
  }

  function closeDetail() {
    detailRequest++;
    detailController?.abort();
    selectedSlug.value = null;
    selectedSourceId.value = null;
    detail.value = null;
    detailError.value = "";
    detailLoading.value = false;
  }

  /** 离开商店页时释放列表/详情数据，避免其随 Pinia 常驻。 */
  function reset() {
    listRequest++;
    detailRequest++;
    tagsRequest++;
    listController?.abort();
    detailController?.abort();
    tagsController?.abort();
    cachedKey = "";
    cachedThemes = [];
    themes.value = [];
    total.value = 0;
    page.value = 1;
    totalPages.value = 1;
    loading.value = false;
    errorMsg.value = "";
    tags.value = [];
    sourceFilter.value = ALL_SOURCES;
    installing.value = {};
    closeDetail();
  }

  /* ---------- 安装操作 ---------- */

  async function installTheme(theme: ThemeSummary): Promise<boolean> {
    const key = installKey(theme);
    if (installing.value[key]) return false;
    installing.value = { ...installing.value, [key]: true };
    try {
      await storeApi.downloadAndInstall(theme.download_url, theme.slug);
      return true;
    } catch (e) {
      console.error("Failed to install theme:", e);
      throw e;
    } finally {
      const next = { ...installing.value };
      delete next[key];
      installing.value = next;
    }
  }

  function isInstalling(theme: ThemeSummary): boolean {
    return Boolean(installing.value[installKey(theme)]);
  }

  return {
    /* state */
    themes,
    total,
    page,
    totalPages,
    loading,
    errorMsg,
    filters,
    tags,
    sourceFilter,
    selectedSlug,
    selectedSourceId,
    detail,
    detailLoading,
    detailError,
    installing,
    /* actions */
    loadThemes,
    loadTags,
    search,
    setTag,
    setSort,
    setPage,
    setSourceFilter,
    loadDetail,
    closeDetail,
    reset,
    installTheme,
    isInstalling,
  };
});
