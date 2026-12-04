<template>
    <RovingFocusGroup as-child orientation="horizontal" loop>
        <nav class="navbar">
            <RovingFocusItem as-child :active="isTabActive('/themes')">
                <RouterLink to="/themes" class="navbar-tab" active-class="active">
                    <span class="tab-icon"
                        ><font-awesome-icon icon="paint-brush"
                    /></span>
                    <span class="tab-label">{{ t("nav.themes") }}</span>
                </RouterLink>
            </RovingFocusItem>
            <RovingFocusItem as-child :active="isTabActive('/store')">
                <RouterLink to="/store" class="navbar-tab" active-class="active">
                    <span class="tab-icon"
                        ><font-awesome-icon icon="store"
                    /></span>
                    <span class="tab-label">{{ t("nav.store") }}</span>
                </RouterLink>
            </RovingFocusItem>
            <RovingFocusItem as-child :active="isTabActive('/settings')">
                <RouterLink
                    to="/settings"
                    class="navbar-tab"
                    active-class="active"
                >
                    <span class="tab-icon"><font-awesome-icon icon="gear" /></span>
                    <span class="tab-label">{{ t("nav.settings") }}</span>
                </RouterLink>
            </RovingFocusItem>
        </nav>
    </RovingFocusGroup>
</template>

<script setup lang="ts">
import { useI18n } from "vue-i18n";
import { useRoute } from "vue-router";
import { RovingFocusGroup, RovingFocusItem } from "reka-ui";

const { t } = useI18n();
const route = useRoute();

function isTabActive(path: string) {
    return route.path === path || route.path.startsWith(`${path}/`);
}
</script>

<style scoped>
/* 所有平台统一使用系统原生标题栏（tauri.conf.json decorations: true），
   此组件不再是自绘标题栏，仅保留应用内导航工具条。 */
.navbar {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 0 16px;
    height: 44px;
    background-color: var(--ui-bg-primary);
    border-bottom: 1px solid var(--ui-border);
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
}

.navbar-tab {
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

.navbar-tab:hover {
    background-color: var(--ui-bg-secondary);
    color: var(--ui-text-primary);
}

.navbar-tab.active {
    color: var(--ui-accent);
    background-color: rgba(37, 99, 235, 0.10);
}

@media (prefers-color-scheme: dark) {
    .navbar-tab.active {
        background-color: rgba(108, 147, 240, 0.16);
    }
}

.tab-icon {
    font-size: 14px;
}

@media (max-width: 768px) {
    .navbar {
        gap: 0;
    }

    .tab-label {
        display: none;
    }
}
</style>