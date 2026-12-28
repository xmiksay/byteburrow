<script setup lang="ts">
import { Share2, Lock, Unlock } from '@lucide/vue'
import type { Shared } from '../../types'
import { getBasename } from '../../utils/file'

defineProps<{
  shares: Shared[]
  selected: Shared | null
}>()

const emit = defineEmits<{ select: [shareId: number] }>()

const shareLabel = (share: Shared) => {
  const basename = share.path ? getBasename(share.path) : 'Root'
  return `${basename} (Storage #${share.storage_id})`
}
</script>

<template>
  <div class="share-selector glass-panel">
    <Share2 :size="18" />
    <select
      :value="selected?.id"
      @change="emit('select', Number(($event.target as HTMLSelectElement).value))"
      class="share-select"
    >
      <option v-for="s in shares" :key="s.id" :value="s.id">{{ shareLabel(s) }}</option>
    </select>
    <div v-if="selected" class="share-meta">
      <span v-if="selected.can_write" class="permission write" title="Write Access">
        <Unlock :size="14" />
      </span>
      <span v-else class="permission read" title="Read Only">
        <Lock :size="14" />
      </span>
    </div>
  </div>
</template>

<style scoped>
.share-selector {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 16px;
  min-width: 280px;
}

.share-select {
  background: none;
  border: none;
  color: var(--text-primary);
  font-weight: 500;
  outline: none;
  flex: 1;
  cursor: pointer;
}

.share-select option {
  background: #1a1a1a;
  color: white;
}

.share-meta {
  display: flex;
  align-items: center;
  gap: 8px;
}

.permission {
  display: flex;
  align-items: center;
  padding: 4px;
  border-radius: 4px;
}

.permission.write {
  color: var(--success-color);
  background: rgba(16, 185, 129, 0.1);
}

.permission.read {
  color: var(--text-secondary);
  background: rgba(255, 255, 255, 0.05);
}
</style>
