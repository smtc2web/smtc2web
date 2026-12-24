import { defineStore } from "pinia";
import { reactive, ref } from "vue";
import type { AppConfig } from "@/types/config";
import { hasTauri, tauriInvoke } from "@/utils";

export const useConfigStore = defineStore("config", () => {
  const config = reactive<AppConfig>({
    server_port: 3030,
    address: "127.0.0.1",
    current_theme: "",
    locale: "zh-CN",
    process_filter: "*",
    auto_check_update: true,
    minimize_to_tray: false,
    lightweight_mode: false,
    font_family:
      '-apple-system, BlinkMacSystemFont, "Segoe UI", "Microsoft YaHei", "PingFang SC", "Hiragino Sans GB", sans-serif',
    store_sources: [],
  });

  const loading = ref(false);
  const saved = ref(false);
  const currentAppId = ref("");

  async function loadConfig() {
    try {
      if (hasTauri()) {
        const data = await tauriInvoke<AppConfig>("get_config");
        Object.assign(config, data);
      }
    } catch (e) {
      console.error("Failed to load config:", e);
    }
  }

  async function saveConfig() {
    loading.value = true;
    saved.value = false;

    try {
      if (hasTauri()) {
        await tauriInvoke("save_config", { configDto: config });
      }
      saved.value = true;
      setTimeout(() => (saved.value = false), 2000);
    } catch (e) {
      console.error("Failed to save config:", e);
      alert("保存配置失败: " + e);
    } finally {
      loading.value = false;
    }
  }

  async function getCurrentAppId() {
    try {
      if (hasTauri()) {
        const appId = await tauriInvoke<string>("get_current_app_id");
        currentAppId.value = appId;
        return appId;
      }
    } catch (e) {
      console.error("Failed to get current app ID:", e);
    }
    return "";
  }

  return {
    config,
    loading,
    saved,
    currentAppId,
    loadConfig,
    saveConfig,
    getCurrentAppId,
  };
});
