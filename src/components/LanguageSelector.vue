<template>
  <SelectRoot
    :model-value="localeStore.currentLocale"
    @update:model-value="onChange"
  >
    <SelectTrigger class="lang-select">
      <span class="lang-select__value">{{ currentLabel }}</span>
    </SelectTrigger>
    <SelectPortal>
      <SelectContent
        class="lang-select-menu"
        position="popper"
        align="start"
        :side-offset="4"
      >
        <SelectViewport>
          <SelectItem
            v-for="lang in localeStore.availableLocales"
            :key="lang.code"
            :value="lang.code"
            class="lang-select-item"
          >
            <SelectItemIndicator class="lang-select-item__check">
              <font-awesome-icon icon="check" />
            </SelectItemIndicator>
            <SelectItemText>{{ lang.name }}</SelectItemText>
          </SelectItem>
        </SelectViewport>
      </SelectContent>
    </SelectPortal>
  </SelectRoot>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import {
  SelectContent,
  SelectItem,
  SelectItemIndicator,
  SelectItemText,
  SelectPortal,
  SelectRoot,
  SelectTrigger,
  SelectViewport,
} from 'reka-ui'
import { useLocaleStore } from '@/stores/locale'

const localeStore = useLocaleStore()

const currentLabel = computed(
  () =>
    localeStore.availableLocales.find(
      (lang) => lang.code === localeStore.currentLocale,
    )?.name ?? localeStore.currentLocale,
)

function onChange(value: unknown) {
  if (typeof value === 'string') {
    localeStore.setLocale(value)
  }
}
</script>

<style scoped>
.lang-select {
  display: inline-flex;
  align-items: center;
  min-width: 160px;
  padding: 8px 32px 8px 12px;
  border: 1px solid var(--ui-border);
  border-radius: var(--ui-radius-md);
  background-color: var(--ui-bg-primary);
  background-image: var(--ui-select-chevron);
  background-repeat: no-repeat;
  background-position: right 12px center;
  color: var(--ui-text-primary);
  font-size: 14px;
  text-align: left;
  cursor: pointer;
  transition: border-color var(--ui-transition-fast);
}

.lang-select:hover {
  border-color: var(--ui-border-hover);
}

.lang-select:focus-visible,
.lang-select[data-state='open'] {
  outline: none;
  border-color: var(--ui-accent);
}

.lang-select__value {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}
</style>

<style>
/* 下拉菜单经 SelectPortal 挂到 body，作用域样式无法命中，使用全局类名。 */
.lang-select-menu {
  z-index: 9000;
  min-width: var(--reka-select-trigger-width, 160px);
  padding: 4px;
  background: var(--ui-bg-card);
  border: 1px solid var(--ui-border);
  border-radius: var(--ui-radius-md);
  box-shadow: var(--ui-shadow-lg);
  color: var(--ui-text-primary);
}

.lang-select-item {
  position: relative;
  display: flex;
  align-items: center;
  padding: 7px 10px 7px 28px;
  border-radius: var(--ui-radius-sm);
  font-size: 13px;
  white-space: nowrap;
  color: var(--ui-text-primary);
  outline: none;
  cursor: pointer;
  user-select: none;
}

.lang-select-item[data-highlighted] {
  background: var(--ui-bg-secondary);
}

.lang-select-item[data-state='checked'] {
  color: var(--ui-accent);
}

.lang-select-item__check {
  position: absolute;
  left: 9px;
  display: inline-flex;
  align-items: center;
  font-size: 11px;
}
</style>
