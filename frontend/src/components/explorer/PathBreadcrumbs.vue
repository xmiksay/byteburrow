<script setup lang="ts">
import { ChevronRight } from '@lucide/vue'

defineProps<{
  segments: string[]
  rootTitle: string
}>()

const emit = defineEmits<{ navigate: [path: string] }>()
</script>

<template>
  <div class="breadcrumb-container glass-panel">
    <button class="btn-icon" @click="emit('navigate', '')" :title="rootTitle">
      <slot name="root-icon" />
    </button>
    <ChevronRight :size="16" class="separator" />
    <div class="breadcrumbs">
      <template v-for="(segment, index) in segments" :key="index">
        <span class="breadcrumb-item" @click="emit('navigate', segments.slice(0, index + 1).join('/'))">
          {{ segment }}
        </span>
        <ChevronRight v-if="index < segments.length - 1" :size="16" class="separator" />
      </template>
    </div>
  </div>
</template>

<style scoped>
.breadcrumb-container {
  flex: 1;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 16px;
  overflow: hidden;
}

.btn-icon {
  padding: 6px;
  border-radius: 6px;
  background: transparent;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.2s;
  display: flex;
  align-items: center;
  justify-content: center;
}

.btn-icon:hover {
  color: var(--text-primary);
}

.breadcrumbs {
  display: flex;
  align-items: center;
  gap: 8px;
  overflow-x: auto;
  scrollbar-width: none;
}

.breadcrumbs::-webkit-scrollbar {
  display: none;
}

.breadcrumb-item {
  cursor: pointer;
  color: var(--text-secondary);
  white-space: nowrap;
  transition: color 0.2s;
}

.breadcrumb-item:hover {
  color: var(--accent-color);
}

.breadcrumb-item:last-child {
  color: var(--text-primary);
  font-weight: 500;
  cursor: default;
}

.separator {
  color: var(--text-secondary);
  opacity: 0.5;
  flex-shrink: 0;
}
</style>
