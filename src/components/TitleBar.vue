<template>
    <!-- deep：Linux（WebKitGTK 不支持 -webkit-app-region）下整个标题栏子区域都可拖动，按钮/链接会被自动排除 -->
    <div data-tauri-drag-region="deep" class="titlebar">
        <div class="titlebar-left">
            <img class="titlebar-icon" src="/app-icon.png" alt="smtc2web" />
            <span class="titlebar-title">smtc2web</span>
        </div>
        <RovingFocusGroup as-child orientation="horizontal" loop>
            <nav class="titlebar-tabs">
                <RovingFocusItem as-child :active="isTabActive('/themes')">
                    <RouterLink to="/themes" class="titlebar-tab" active-class="active">
                        <span class="tab-icon"><font-awesome-icon icon="paint-brush" /></span>
                        <span class="tab-label">{{ t("nav.themes") }}</span>
                    </RouterLink>
                </RovingFocusItem>
                <RovingFocusItem as-child :active="isTabActive('/store')">
                    <RouterLink to="/store" class="titlebar-tab" active-class="active">
                        <span class="tab-icon"><font-awesome-icon icon="store" /></span>
                        <span class="tab-label">{{ t("nav.store") }}</span>
                    </RouterLink>
                </RovingFocusItem>
                <RovingFocusItem as-child :active="isTabActive('/settings')">
                    <RouterLink to="/settings" class="titlebar-tab" active-class="active">
                        <span class="tab-icon"><font-awesome-icon icon="gear" /></span>
                        <span class="tab-label">{{ t("nav.settings") }}</span>
                    </RouterLink>
                </RovingFocusItem>
                <RovingFocusItem as-child :active="isTabActive('/about')">
                    <RouterLink to="/about" class="titlebar-tab" active-class="active">
                        <span class="tab-icon"><font-awesome-icon icon="info-circle" /></span>
                        <span class="tab-label">{{ t("nav.about") }}</span>
                    </RouterLink>
                </RovingFocusItem>
            </nav>
        </RovingFocusGroup>
        <div class="titlebar-controls">
            <AppTooltip :content="t('titlebar.minimize')">
                <button class="titlebar-btn" @mousedown.prevent="minimize">
                    <svg width="12" height="12" viewBox="0 0 12 12">
                        <rect x="0" y="5.5" width="12" height="1" fill="currentColor" />
                    </svg>
                </button>
            </AppTooltip>
            <AppTooltip :content="isMaximized ? t('titlebar.restore') : t('titlebar.maximize')">
                <button class="titlebar-btn" @mousedown.prevent="toggleMaximize">
                    <svg v-if="!isMaximized" width="12" height="12" viewBox="0 0 12 12">
                        <rect x="1" y="1" width="10" height="10" stroke="currentColor" stroke-width="1" fill="none" />
                    </svg>
                    <svg v-else width="12" height="12" viewBox="0 0 12 12">
                        <rect x="3" y="0" width="9" height="9" stroke="currentColor" stroke-width="1" fill="none" />
                        <rect x="0" y="3" width="9" height="9" stroke="currentColor" stroke-width="1" fill="var(--ui-bg-primary)" />
                    </svg>
                </button>
            </AppTooltip>
            <AppTooltip :content="t('titlebar.close')">
                <button class="titlebar-btn titlebar-btn-close" @mousedown.prevent="closeWindow">
                    <svg width="12" height="12" viewBox="0 0 12 12">
                        <line x1="0" y1="0" x2="12" y2="12" stroke="currentColor" stroke-width="1.2" />
                        <line x1="12" y1="0" x2="0" y2="12" stroke="currentColor" stroke-width="1.2" />
                    </svg>
                </button>
            </AppTooltip>
        </div>
    </div>
</template>

<script setup lang="ts">
import { ref, onMounted, onBeforeUnmount } from "vue";
import { useI18n } from "vue-i18n";
import { useRoute } from "vue-router";
import { RovingFocusGroup, RovingFocusItem } from "reka-ui";
import { hasTauri, tauriInvoke } from "@/utils";
import AppTooltip from "@/components/AppTooltip.vue";

const { t } = useI18n();
const route = useRoute();

function isTabActive(path: string) {
    return route.path === path || route.path.startsWith(`${path}/`);
}
const isMaximized = ref(false);
let maximizeSyncTimer: ReturnType<typeof setTimeout> | null = null;

async function syncMaximizedState() {
    if (!hasTauri()) return;
    try {
        isMaximized.value = await tauriInvoke<boolean>("window_is_maximized");
    } catch {
        /* ignore */
    }
}

function scheduleMaximizedSync() {
    if (maximizeSyncTimer) clearTimeout(maximizeSyncTimer);
    maximizeSyncTimer = setTimeout(syncMaximizedState, 160);
}

async function minimize() {
    try { await tauriInvoke("window_minimize"); } catch { /* ignore */ }
}

async function toggleMaximize() {
    if (!hasTauri()) return;
    try {
        isMaximized.value = await tauriInvoke<boolean>("window_toggle_maximize");
    } catch {
        /* ignore */
    }
}

async function closeWindow() {
    try { await tauriInvoke("window_close"); } catch { /* ignore */ }
}

onMounted(() => {
    syncMaximizedState();
    window.addEventListener("resize", scheduleMaximizedSync);
});

onBeforeUnmount(() => {
    window.removeEventListener("resize", scheduleMaximizedSync);
    if (maximizeSyncTimer) clearTimeout(maximizeSyncTimer);
});
</script>

<style scoped>
.titlebar {
    display: flex;
    align-items: center;
    height: var(--titlebar-height);
    background-color: var(--ui-bg-primary);
    border-bottom: 1px solid var(--ui-border);
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
    -webkit-app-region: drag;
}

.titlebar-left {
    display: flex;
    align-items: center;
    gap: 8px;
    padding-left: 12px;
    /* 与右侧窗口控制按钮等宽，保证中间导航在整条标题栏中真正居中 */
    flex: 1 1 0;
    min-width: 0;
}

.titlebar-icon {
    width: 18px;
    height: 18px;
    border-radius: 3px;
}

.titlebar-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--ui-text-primary);
}

/* Navigation tabs */
.titlebar-tabs {
    display: flex;
    align-items: center;
    gap: 4px;
    height: 100%;
    flex-shrink: 0;
    -webkit-app-region: no-drag;
}

.titlebar-tab {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 12px;
    height: 32px;
    border: none;
    background: transparent;
    color: var(--ui-text-secondary);
    font-size: 13px;
    font-weight: 500;
    text-decoration: none;
    border-radius: var(--ui-radius-md);
    transition: all var(--ui-transition-fast);
    cursor: pointer;
}

.titlebar-tab:hover {
    background-color: var(--ui-bg-secondary);
    color: var(--ui-text-primary);
}

.titlebar-tab.active {
    color: var(--ui-accent);
    background-color: rgba(37, 99, 235, 0.10);
}

@media (prefers-color-scheme: dark) {
    .titlebar-tab.active {
        background-color: rgba(108, 147, 240, 0.16);
    }
}

.tab-icon {
    font-size: 14px;
}

/* Window controls */
.titlebar-controls {
    display: flex;
    height: 100%;
    flex: 1 1 0;
    justify-content: flex-end;
    min-width: 0;
    -webkit-app-region: no-drag;
}

.titlebar-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 46px;
    height: 100%;
    border: none;
    background: transparent;
    color: var(--ui-text-secondary);
    cursor: pointer;
    transition: background-color var(--ui-transition-fast);
}

.titlebar-btn:hover {
    background-color: var(--ui-bg-secondary);
}

.titlebar-btn-close:hover {
    background-color: #e81123;
    color: #ffffff;
}

@media (max-width: 768px) {
    .titlebar-title {
        display: none;
    }

    .titlebar-tabs {
        gap: 0;
    }

    .tab-label {
        display: none;
    }
}
</style>
