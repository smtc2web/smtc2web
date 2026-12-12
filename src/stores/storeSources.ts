/**
 * 主题商店源管理
 *
 * 官方源内置且不可删除，自定义源持久化到应用配置（config.toml）。
 * 非 Tauri 环境（如浏览器开发预览）退化为 localStorage。
 */
import { computed, ref } from "vue";
import { defineStore } from "pinia";
import { useConfigStore } from "@/stores/config";
import {
  OFFICIAL_STORE_ID,
  OFFICIAL_STORE_URL,
  normalizeStoreUrl,
} from "@/api/store";
import type { StoreSource, StoreSourceConfig } from "@/types/store";
import { hasTauri } from "@/utils";

const LOCAL_STORAGE_KEY = "smtc2web.store-sources";

function cloneConfig(source: StoreSourceConfig): StoreSourceConfig {
  return { id: source.id, name: source.name, url: source.url };
}

function readLocalSources(): StoreSourceConfig[] {
  try {
    const raw = localStorage.getItem(LOCAL_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (item): item is StoreSourceConfig =>
        Boolean(item) &&
        typeof item === "object" &&
        typeof (item as StoreSourceConfig).id === "string" &&
        typeof (item as StoreSourceConfig).name === "string" &&
        typeof (item as StoreSourceConfig).url === "string",
    );
  } catch {
    return [];
  }
}

function createId(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID();
  }
  return `source-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

export const useStoreSources = defineStore("storeSources", () => {
  const configStore = useConfigStore();

  const initial = hasTauri()
    ? (configStore.config.store_sources ?? [])
    : readLocalSources();
  const customSources = ref<StoreSourceConfig[]>(initial.map(cloneConfig));
  const saving = ref(false);

  /** 官方源 + 自定义源 */
  const sources = computed<StoreSource[]>(() => [
    {
      id: OFFICIAL_STORE_ID,
      name: "smtc2web",
      url: OFFICIAL_STORE_URL,
      builtin: true,
    },
    ...customSources.value.map((source) => ({ ...source, builtin: false })),
  ]);

  function getSource(id: string | undefined): StoreSource | undefined {
    return sources.value.find((source) => source.id === id);
  }

  function findByUrl(url: string): StoreSource | undefined {
    const normalized = normalizeStoreUrl(url) ?? url.trim().toLowerCase();
    return sources.value.find(
      (source) =>
        (normalizeStoreUrl(source.url) ?? source.url.toLowerCase()) === normalized,
    );
  }

  async function persist() {
    saving.value = true;
    try {
      const plain = customSources.value.map(cloneConfig);
      configStore.config.store_sources = plain;
      if (hasTauri()) {
        await configStore.saveConfig();
      } else {
        localStorage.setItem(LOCAL_STORAGE_KEY, JSON.stringify(plain));
      }
    } finally {
      saving.value = false;
    }
  }

  /** 添加自定义源，返回错误消息（成功时为 null）。 */
  async function addSource(name: string, url: string): Promise<string | null> {
    const trimmedName = name.trim();
    if (!trimmedName) return "invalidName";

    const normalizedUrl = normalizeStoreUrl(url);
    if (!normalizedUrl) return "invalidUrl";
    if (findByUrl(normalizedUrl)) return "duplicate";

    customSources.value = [
      ...customSources.value,
      { id: createId(), name: trimmedName, url: normalizedUrl },
    ];
    await persist();
    return null;
  }

  /** 删除自定义源（官方源不可删除）。 */
  async function removeSource(id: string) {
    if (id === OFFICIAL_STORE_ID) return;
    customSources.value = customSources.value.filter((source) => source.id !== id);
    await persist();
  }

  return {
    sources,
    customSources,
    saving,
    getSource,
    findByUrl,
    addSource,
    removeSource,
  };
});
