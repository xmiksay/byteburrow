<script setup lang="ts">
import { X, Maximize2, Minimize2, Info, Tag as TagIcon } from '@lucide/vue'
import type { DirectoryEntry } from '../../types'
import { getBasename } from '../../utils/file'

withDefaults(defineProps<{
  entry: DirectoryEntry
  tagName: (tagId: string) => string
  /** Show the tag button: the caller may change the entry's tags. */
  canTag: boolean
  canFullscreen?: boolean
}>(), { canFullscreen: true })

const showMeta = defineModel<boolean>('showMeta', { required: true })
const isFullscreen = defineModel<boolean>('fullscreen', { required: true })

const emit = defineEmits<{ tags: []; close: [] }>()
</script>

<!--
  Header of the file and media viewers: name, path, tags and the window
  actions. Slots: `icon` (the file-type icon), `actions` (viewer-specific
  buttons before the common ones).
-->
<template>
  <header class="viewer-header">
    <div class="file-info">
      <slot name="icon" />
      <div class="file-meta">
        <h3>{{ getBasename(entry.path) }}</h3>
        <span class="path-label">{{ entry.path }}</span>
      </div>
    </div>

    <div class="header-tags" v-if="entry.tags?.length">
      <span v-for="tagId in entry.tags" :key="tagId" class="tag-pill">
        {{ tagName(tagId) }}
      </span>
    </div>

    <div class="viewer-actions">
      <slot name="actions" />

      <button class="btn-icon" :class="{ active: showMeta }" @click="showMeta = !showMeta" title="File Info">
        <Info :size="20" />
      </button>

      <button v-if="canTag" class="btn-icon" @click="emit('tags')" title="Manage Tags">
        <TagIcon :size="20" />
      </button>

      <div v-if="$slots.actions" class="header-divider"></div>

      <button
        v-if="canFullscreen"
        class="btn-icon"
        @click="isFullscreen = !isFullscreen"
        :title="isFullscreen ? 'Exit Fullscreen' : 'Fullscreen'"
      >
        <Minimize2 v-if="isFullscreen" :size="20" />
        <Maximize2 v-else :size="20" />
      </button>

      <button class="btn-icon close" @click="emit('close')" title="Close">
        <X :size="20" />
      </button>
    </div>
  </header>
</template>

<style scoped>
.viewer-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 16px 24px;
  background: rgba(255, 255, 255, 0.03);
  border-bottom: 1px solid var(--border-color);
  z-index: 10;
}

.file-info {
  display: flex;
  align-items: center;
  gap: 16px;
}

.file-info :slotted(.file-icon) {
  color: var(--accent-color);
}

.file-meta h3 {
  font-size: 1.125rem;
  font-weight: 600;
  margin: 0;
}

.path-label {
  font-family: monospace;
}

.header-tags {
  display: flex;
  gap: 8px;
  margin-left: 20px;
  flex: 1;
  overflow: hidden;
}

.tag-pill {
  font-size: 0.7rem;
  padding: 2px 8px;
  background: rgba(59, 130, 246, 0.2);
  color: var(--accent-color);
  border-radius: 4px;
  white-space: nowrap;
  border: 1px solid rgba(59, 130, 246, 0.3);
}

.viewer-actions {
  display: flex;
  align-items: center;
  gap: 16px;
}

.header-divider {
  width: 1px;
  height: 24px;
  background: var(--border-color);
}

.btn-icon {
  padding: 8px;
  border-radius: 8px;
  background: none;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.2s;
}

.btn-icon:hover {
  color: var(--text-primary);
  background: rgba(255, 255, 255, 0.05);
}

.btn-icon.active {
  color: var(--accent-color);
  background: rgba(59, 130, 246, 0.1);
}

.btn-icon.close:hover {
  color: #ef4444;
  background: rgba(239, 68, 68, 0.1);
}
</style>
