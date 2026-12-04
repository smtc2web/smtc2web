<template>
  <DialogRoot :open="visible" @update:open="(v) => { if (!v) $emit('close') }">
    <DialogPortal>
      <DialogOverlay class="sources-overlay" @click="$emit('close')" />
      <DialogContent class="sources-dialog">
        <DialogTitle class="sources-title">{{ t('store.sources.title') }}</DialogTitle>
        <DialogDescription class="sources-desc">
          {{ t('store.sources.hint') }}
        </DialogDescription>

        <!-- 已添加的商店源 -->
        <ul class="sources-list">
          <li v-for="source in sources" :key="source.id" class="source-item">
            <div class="source-item__info">
              <span class="source-item__name">
                {{ source.name }}
                <span v-if="source.builtin" class="source-item__badge">
                  {{ t('store.sources.official') }}
                </span>
              </span>
              <span class="source-item__url">{{ source.url }}</span>
            </div>
            <AppTooltip
              v-if="!source.builtin"
              :content="t('store.sources.delete')"
            >
              <button
                class="source-item__remove"
                :disabled="saving"
                @click="handleRemove(source.id)"
              >
                <font-awesome-icon icon="trash" />
              </button>
            </AppTooltip>
          </li>
        </ul>

        <!-- 添加新源 -->
        <form class="source-form" @submit.prevent="handleAdd">
          <h4>{{ t('store.sources.addTitle') }}</h4>
          <div class="source-form__row">
            <label class="source-field">
              <span>{{ t('store.sources.name') }}</span>
              <input
                v-model="name"
                type="text"
                :placeholder="t('store.sources.namePlaceholder')"
                :disabled="adding"
                maxlength="64"
              />
            </label>
            <label class="source-field source-field--url">
              <span>{{ t('store.sources.url') }}</span>
              <input
                v-model="url"
                type="url"
                :placeholder="t('store.sources.urlPlaceholder')"
                :disabled="adding"
                spellcheck="false"
              />
            </label>
          </div>
          <p v-if="error" class="source-form__error">
            <font-awesome-icon icon="exclamation-circle" />
            {{ error }}
          </p>
          <div class="source-form__actions">
            <button
              type="submit"
              class="btn btn-primary"
              :disabled="adding || saving"
            >
              <font-awesome-icon v-if="adding" icon="spinner" spin />
              <font-awesome-icon v-else icon="plus" />
              {{ t('store.sources.add') }}
            </button>
          </div>
        </form>

        <div class="sources-footer">
          <button class="btn btn-ghost" @click="$emit('close')">
            {{ t('common.close') }}
          </button>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>

<script setup lang="ts">
import { ref } from "vue";
import { useI18n } from "vue-i18n";
import { storeToRefs } from "pinia";
import {
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
} from "reka-ui";
import { useStoreSources } from "@/stores/storeSources";
import AppTooltip from "@/components/AppTooltip.vue";

interface Props {
  visible: boolean;
}

defineProps<Props>();
const emit = defineEmits<{
  close: [];
  changed: [];
}>();

const { t, te } = useI18n();
const sourceStore = useStoreSources();
const { sources, saving } = storeToRefs(sourceStore);

const name = ref("");
const url = ref("");
const error = ref("");
const adding = ref(false);

async function handleAdd() {
  error.value = "";
  adding.value = true;
  try {
    const code = await sourceStore.addSource(name.value, url.value);
    if (code) {
      const key = `store.sources.errors.${code}`;
      error.value = te(key) ? t(key) : t("store.sources.errors.saveFailed");
      return;
    }
    name.value = "";
    url.value = "";
    emit("changed");
  } catch {
    error.value = t("store.sources.errors.saveFailed");
  } finally {
    adding.value = false;
  }
}

async function handleRemove(id: string) {
  try {
    await sourceStore.removeSource(id);
    emit("changed");
  } catch {
    error.value = t("store.sources.errors.saveFailed");
  }
}
</script>

<style scoped>
.sources-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.5);
  z-index: 9999;
}

.sources-overlay[data-state="open"] {
  animation: sources-fade-in 0.2s ease;
}

.sources-dialog {
  position: fixed;
  top: 50%;
  left: 50%;
  transform: translate(-50%, -50%);
  z-index: 10000;
  width: 90%;
  max-width: 620px;
  max-height: 85vh;
  overflow-y: auto;
  padding: var(--ui-space-lg);
  display: flex;
  flex-direction: column;
  gap: var(--ui-space-md);
  background: var(--ui-bg-card);
  border-radius: var(--ui-radius-lg);
  box-shadow: var(--ui-shadow-lg);
  outline: none;
}

.sources-dialog[data-state="open"] {
  animation: sources-pop-in 0.24s cubic-bezier(0.16, 1, 0.3, 1);
}

.sources-title {
  margin: 0;
  font-size: 18px;
  font-weight: 700;
  color: var(--ui-text-primary);
}

.sources-desc {
  margin: 0;
  font-size: 13px;
  line-height: 1.5;
  color: var(--ui-text-secondary);
}

.sources-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: var(--ui-space-sm);
}

.source-item {
  display: flex;
  align-items: center;
  gap: var(--ui-space-md);
  padding: var(--ui-space-sm) var(--ui-space-md);
  border: 1px solid var(--ui-border);
  border-radius: var(--ui-radius-md);
  background: var(--ui-bg-secondary);
}

.source-item__info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.source-item__name {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 14px;
  font-weight: 600;
  color: var(--ui-text-primary);
}

.source-item__badge {
  font-size: 11px;
  font-weight: 500;
  padding: 1px 6px;
  border-radius: 999px;
  color: var(--ui-accent);
  background: color-mix(in srgb, var(--ui-accent) 14%, transparent);
}

.source-item__url {
  font-size: 12px;
  color: var(--ui-text-tertiary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.source-item__remove {
  flex-shrink: 0;
  width: 30px;
  height: 30px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid var(--ui-border);
  border-radius: var(--ui-radius-sm);
  background: var(--ui-bg-primary);
  color: var(--ui-text-secondary);
  cursor: pointer;
  transition: all var(--ui-transition-fast);
}

.source-item__remove:hover:not(:disabled) {
  color: var(--ui-error);
  border-color: var(--ui-error);
}

.source-item__remove:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.source-form {
  padding: var(--ui-space-md);
  border: 1px dashed var(--ui-border);
  border-radius: var(--ui-radius-md);
  display: flex;
  flex-direction: column;
  gap: var(--ui-space-sm);
}

.source-form h4 {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  color: var(--ui-text-primary);
}

.source-form__row {
  display: flex;
  gap: var(--ui-space-sm);
}

.source-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 12px;
  color: var(--ui-text-secondary);
}

.source-field--url {
  flex: 1;
}

.source-field input {
  padding: 8px 10px;
  border: 1px solid var(--ui-border);
  border-radius: var(--ui-radius-sm);
  font-size: 13px;
  background: var(--ui-bg-primary);
  color: var(--ui-text-primary);
  transition: border-color var(--ui-transition-fast);
}

.source-field input:focus {
  outline: none;
  border-color: var(--ui-accent);
}

.source-field input::placeholder {
  color: var(--ui-text-tertiary);
}

.source-form__error {
  display: flex;
  align-items: center;
  gap: var(--ui-space-xs);
  margin: 0;
  font-size: 12px;
  color: var(--ui-error);
}

.source-form__actions {
  display: flex;
  justify-content: flex-end;
}

.sources-footer {
  display: flex;
  justify-content: flex-end;
  border-top: 1px solid var(--ui-border);
  padding-top: var(--ui-space-sm);
}

.btn {
  padding: 8px 16px;
  border: none;
  border-radius: var(--ui-radius-md);
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: var(--ui-space-xs);
  transition: all var(--ui-transition-fast);
}

.btn-primary {
  background: var(--ui-accent);
  color: var(--ui-text-on-accent);
}

.btn-primary:hover:not(:disabled) {
  background: var(--ui-accent-hover);
}

.btn-ghost {
  background: var(--ui-bg-secondary);
  color: var(--ui-text-secondary);
  border: 1px solid var(--ui-border);
}

.btn-ghost:hover {
  background: var(--ui-bg-tertiary);
  color: var(--ui-text-primary);
}

.btn:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

@keyframes sources-fade-in {
  from { opacity: 0; }
  to { opacity: 1; }
}

@keyframes sources-pop-in {
  from { opacity: 0; transform: translate(-50%, -48%) scale(0.96); }
  to { opacity: 1; transform: translate(-50%, -50%) scale(1); }
}

@media (max-width: 640px) {
  .source-form__row {
    flex-direction: column;
  }
}

@media (prefers-reduced-motion: reduce) {
  .sources-overlay,
  .sources-dialog {
    animation: none !important;
  }
}
</style>
