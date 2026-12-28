<script setup lang="ts">
import { Search } from '@lucide/vue'
import type { Tag } from '../../types'

defineProps<{
  allTags: Tag[]
  activeTags: number[]
}>()

const name = defineModel<string>('name', { required: true })
const emit = defineEmits<{ toggleTag: [tagId: number] }>()
</script>

<template>
  <div class="filter-bar glass-panel">
    <div class="filter-input-wrapper">
      <Search :size="16" class="filter-input-icon" />
      <input
        v-model="name"
        type="text"
        class="filter-input"
        placeholder="Filter by name..."
      />
    </div>
    <div v-if="allTags.length > 0" class="filter-tags">
      <span
        v-for="tag in allTags"
        :key="tag.id"
        class="filter-tag"
        :class="{ active: activeTags.includes(tag.id) }"
        @click="emit('toggleTag', tag.id)"
      >
        {{ tag.name }}
      </span>
    </div>
  </div>
</template>

<style scoped>
.filter-bar {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 8px 16px;
}

.filter-input-wrapper {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 180px;
}

.filter-input-icon {
  color: var(--text-secondary);
  flex-shrink: 0;
}

.filter-input {
  background: none;
  border: none;
  color: var(--text-primary);
  outline: none;
  font-size: 0.8125rem;
  width: 100%;
}

.filter-input::placeholder {
  color: var(--text-secondary);
  opacity: 0.6;
}

.filter-tags {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  overflow: hidden;
}

.filter-tag {
  font-size: 0.65rem;
  padding: 2px 8px;
  background: rgba(255, 255, 255, 0.05);
  color: var(--text-secondary);
  border-radius: 4px;
  border: 1px solid var(--border-color);
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.2s;
  user-select: none;
}

.filter-tag:hover {
  background: rgba(59, 130, 246, 0.08);
  color: var(--text-primary);
}

.filter-tag.active {
  background: rgba(59, 130, 246, 0.15);
  color: var(--accent-color);
  border-color: rgba(59, 130, 246, 0.3);
}
</style>
