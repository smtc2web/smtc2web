import { defineStore } from 'pinia'
import { ref } from 'vue'
import { useConfigStore } from './config'
import { hasTauri, tauriInvoke } from '@/utils'

export interface UpdateCheckResult {
  has_update: boolean;
  current_version: string;
  latest_version: string;
  notes: string | null;
  error: string | null;
  /** Flatpak 等由外部包管理器维护的版本不提供应用内更新 */
  managed_by_flatpak: boolean;
}

export interface UpdateProgress {
  /** 已下载字节数 */
  downloaded: number;
  /** 总字节数（未知时为 null） */
  total: number | null;
  /** 百分比（0–100，未知时为 null） */
  percent: number | null;
}

export const useUpdateStore = defineStore("update", () => {
  const configStore = useConfigStore();
  const checking = ref(false);
  const downloading = ref(false);
  const lastResult = ref<UpdateCheckResult | null>(null);
  const showDialog = ref(false);
  const downloadError = ref<string | null>(null);
  const progress = ref<UpdateProgress | null>(null);

  async function checkForUpdates(forceDialog = false): Promise<UpdateCheckResult | null> {
    if (!hasTauri()) return null;
    checking.value = true;
    downloadError.value = null;

    try {
      // 让后端按当前界面语言选择博客更新日志：zh-* 使用中文，其余使用英文。
      const result = await tauriInvoke<UpdateCheckResult>("check_update", {
        locale: configStore.config.locale,
      });
      lastResult.value = result;
      // 手动触发（如托盘菜单）时总是展示结果对话框，让用户得到明确反馈。
      if (forceDialog || result.has_update || result.error) {
        showDialog.value = true;
      }
      return result;
    } catch (e) {
      console.error("Failed to check for updates:", e);
      lastResult.value = {
        has_update: false,
        current_version: "",
        latest_version: "",
        notes: null,
        error: String(e),
        managed_by_flatpak: false,
      };
      if (forceDialog) {
        showDialog.value = true;
      }
      return lastResult.value;
    } finally {
      checking.value = false;
    }
  }

  async function downloadAndInstall(): Promise<void> {
    if (!hasTauri()) return;
    if (!lastResult.value?.has_update) return;
    downloading.value = true;
    downloadError.value = null;
    progress.value = { downloaded: 0, total: null, percent: null };

    try {
      await tauriInvoke("start_update");
    } catch (e) {
      console.error("Failed to download update:", e);
      downloadError.value = String(e);
      throw e;
    } finally {
      downloading.value = false;
    }
  }

  function setProgress(payload: UpdateProgress) {
    progress.value = payload;
  }

  function closeDialog() {
    showDialog.value = false;
    downloadError.value = null;
    progress.value = null;
  }

  return {
    checking,
    downloading,
    lastResult,
    showDialog,
    downloadError,
    progress,
    checkForUpdates,
    downloadAndInstall,
    setProgress,
    closeDialog,
  };
});
