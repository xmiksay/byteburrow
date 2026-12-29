<script setup lang="ts">
import { Search, X } from '@lucide/vue'
import { PHOTO_PALETTE } from '../../utils/photoColor'

defineProps<{
  /** The selected palette colour, '' for none. */
  color: string
  /** A filter is applied, so "clear" has something to do. */
  active: boolean
}>()

const keyword = defineModel<string>('keyword', { required: true })

const emit = defineEmits<{
  /** Commit the typed keyword (Enter or leaving the field). */
  apply: []
  toggleColor: [name: string]
  clear: []
}>()
</script>

<template>
  <div class="photo-filter">
    <label class="keyword-search">
      <Search :size="14" />
      <input
        v-model="keyword"
        type="search"
        maxlength="40"
        placeholder="Search keywords"
        aria-label="Search keywords"
        @change="emit('apply')"
      />
    </label>
    <div class="color-filter" role="group" aria-label="Filter by colour">
      <button
        v-for="[name, hex] in PHOTO_PALETTE"
        :key="name"
        type="button"
        class="color-swatch"
        :class="{ selected: color === name }"
        :style="{ background: hex }"
        :title="name"
        :aria-label="name"
        :aria-pressed="color === name"
        @click="emit('toggleColor', name)"
      ></button>
    </div>
    <button v-if="active" type="button" class="clear-filter" title="Clear filter" @click="emit('clear')">
      <X :size="14" />
    </button>
  </div>
</template>

<style scoped>
.photo-filter {
  display: flex;
  gap: 12px;
  align-items: center;
  flex-wrap: wrap;
}

.keyword-search {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border: 1px solid var(--border-color);
  border-radius: 8px;
  color: var(--text-secondary);
}

.keyword-search input {
  background: transparent;
  border: none;
  outline: none;
  color: var(--text-primary);
  font-size: 0.8rem;
  width: 160px;
}

.color-filter {
  display: flex;
  gap: 4px;
  flex-wrap: wrap;
}

.color-swatch {
  width: 16px;
  height: 16px;
  padding: 0;
  border-radius: 50%;
  border: 1px solid var(--border-color);
  cursor: pointer;
  transition: transform 0.15s;
}

.color-swatch:hover {
  transform: scale(1.2);
}

.color-swatch.selected {
  outline: 2px solid var(--accent-color);
  outline-offset: 1px;
}

.clear-filter {
  display: flex;
  align-items: center;
  padding: 4px;
  background: transparent;
  border: 1px solid var(--border-color);
  border-radius: 6px;
  color: var(--text-secondary);
  cursor: pointer;
}

.clear-filter:hover {
  color: var(--text-primary);
}
</style>
