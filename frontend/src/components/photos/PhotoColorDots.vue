<script setup lang="ts">
import type { PhotoColor } from '../../types'
import { formatShare, paletteHex } from '../../utils/photoColor'

defineProps<{ colors: PhotoColor[] }>()
</script>

<template>
  <div class="color-dots">
    <span v-for="c in colors" :key="c.name" class="color-item" :title="`${c.name} ${formatShare(c.share)}`">
      <span class="color-dot" :style="{ background: paletteHex(c.name) }"></span>
      <span class="color-label">{{ c.name }} {{ formatShare(c.share) }}</span>
    </span>
  </div>
</template>

<style scoped>
.color-dots {
  display: flex;
  gap: 10px;
  flex-wrap: wrap;
  align-items: center;
}

.color-item {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--text-secondary);
  font-size: 0.7rem;
}

.color-dot {
  width: 12px;
  height: 12px;
  border-radius: 50%;
  border: 1px solid var(--border-color);
}
</style>
