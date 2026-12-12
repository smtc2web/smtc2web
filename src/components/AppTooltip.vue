<template>
  <TooltipRoot>
    <TooltipTrigger as-child>
      <slot />
    </TooltipTrigger>
    <TooltipPortal>
      <TooltipContent class="app-tooltip" :side="side" :side-offset="6">
        {{ content }}
      </TooltipContent>
    </TooltipPortal>
  </TooltipRoot>
</template>

<script setup lang="ts">
import {
  TooltipContent,
  TooltipPortal,
  TooltipRoot,
  TooltipTrigger,
} from 'reka-ui'

withDefaults(
  defineProps<{
    content: string
    side?: 'top' | 'right' | 'bottom' | 'left'
  }>(),
  { side: 'bottom' },
)
</script>

<style>
/* Tooltip 经 Portal 挂到 body，使用全局类名并由主题变量着色。 */
.app-tooltip {
  z-index: 10001;
  max-width: 280px;
  padding: 6px 10px;
  border-radius: var(--ui-radius-sm);
  background: var(--ui-text-primary);
  color: var(--ui-bg-primary);
  font-size: 12px;
  line-height: 1.4;
  box-shadow: var(--ui-shadow-md);
  pointer-events: none;
  user-select: none;
}

.app-tooltip[data-state='delayed-open'] {
  animation: app-tooltip-in 0.12s ease;
}

@keyframes app-tooltip-in {
  from {
    opacity: 0;
    transform: translateY(-2px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}

@media (prefers-reduced-motion: reduce) {
  .app-tooltip[data-state='delayed-open'] {
    animation: none;
  }
}
</style>
