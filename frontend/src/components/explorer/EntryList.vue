<script setup lang="ts">
import { computed, type Component } from 'vue'
import { Folder, ArrowLeft, Download, Eye, Link, Pen, Trash, Hash, Share2, Search, Tag as TagIcon } from '@lucide/vue'
import type { DirectoryEntry } from '../../types'
import { formatSize, formatDate, getBasename, entryCategory, getThumbnailUrl } from '../../utils/file'
import { rawUrl } from '../../utils/url'
import Thumb from '../Thumb.vue'
import FileIcon from '../FileIcon.vue'

export type EntryAction = 'rename' | 'delete' | 'tags' | 'hash' | 'share'

const props = withDefaults(defineProps<{
  storageId: string
  /** The filtered, sorted entries to show. */
  entries: DirectoryEntry[]
  /** Size of the unfiltered listing, to tell "empty" from "nothing matches". */
  totalCount: number
  loading: boolean
  showParent: boolean
  /** Row actions after View/Download, in display order. */
  actions: EntryAction[]
  tagName: (tagId: string) => string
  actionsWidth?: string
}>(), { actionsWidth: '140px' })

const emit = defineEmits<{
  open: [entry: DirectoryEntry]
  up: []
  action: [action: EntryAction, entry: DirectoryEntry]
}>()

const ACTIONS: Record<EntryAction, { icon: Component; title: string; cls?: string }> = {
  rename: { icon: Pen, title: 'Rename' },
  delete: { icon: Trash, title: 'Delete', cls: 'danger' },
  tags: { icon: TagIcon, title: 'Manage Tags' },
  hash: { icon: Hash, title: 'Calculate Hash' },
  share: { icon: Share2, title: 'Share', cls: 'share' },
}

// Hashing applies to file content only.
const actionsFor = (entry: DirectoryEntry) =>
  props.actions.filter(a => a !== 'hash' || entry.entry_type !== 'Directory')

const fileUrl = (entry: DirectoryEntry, download: boolean) => rawUrl(props.storageId, entry.path, { download })

const gridStyle = computed(() => ({ '--actions-col': props.actionsWidth }))
</script>

<template>
  <div class="explorer-content glass-panel fade-in" :style="gridStyle">
    <div class="table-header">
      <div class="col-name">Name</div>
      <div class="col-size">Size</div>
      <div class="col-date">Modified</div>
      <div class="col-actions"></div>
    </div>

    <div v-if="loading" class="loading-overlay">
      <div class="spinner"></div>
    </div>

    <div class="entries-list">
      <div v-if="showParent" class="entry-row parent-dir" @click="emit('up')">
        <div class="col-name">
          <ArrowLeft :size="18" class="entry-icon" />
          <span>..</span>
        </div>
        <div class="col-size">-</div>
        <div class="col-date">-</div>
        <div class="col-actions"></div>
      </div>

      <div v-for="entry in entries" :key="entry.path" class="entry-row" @click="emit('open', entry)">
        <div class="col-name">
          <FileIcon v-if="entry.entry_type === 'Directory'" category="folder" class="entry-icon folder" />
          <Link v-else-if="entry.entry_type === 'Symlink'" :size="18" class="entry-icon symlink" />
          <div v-else class="entry-thumbnail-container">
            <Thumb
              :src="getThumbnailUrl(entry, 'mini')"
              :category="entryCategory(entry)"
              :alt="getBasename(entry.path)"
              class="entry-thumbnail"
              loading="lazy"
            >
              <template #fallback><FileIcon :category="entryCategory(entry)" class="entry-icon file" /></template>
            </Thumb>
          </div>

          <slot name="name" :entry="entry">
            <span class="entry-name">{{ getBasename(entry.path) }}</span>
          </slot>

          <div class="entry-tags" v-if="entry.tags?.length">
            <span v-for="tagId in entry.tags" :key="tagId" class="tag-pill">
              {{ tagName(tagId) }}
            </span>
          </div>
        </div>
        <div class="col-size">{{ formatSize(entry.size) }}</div>
        <div class="col-date">{{ formatDate(entry.modified_at) }}</div>
        <div class="col-actions" @click.stop>
          <div class="action-buttons">
            <template v-if="entry.entry_type !== 'Directory'">
              <a :href="fileUrl(entry, false)" target="_blank" class="btn-icon-sm" title="View">
                <Eye :size="16" />
              </a>
              <a :href="fileUrl(entry, true)" class="btn-icon-sm" title="Download">
                <Download :size="16" />
              </a>
            </template>
            <button
              v-for="action in actionsFor(entry)"
              :key="action"
              class="btn-icon-sm"
              :class="ACTIONS[action].cls"
              :title="ACTIONS[action].title"
              @click="emit('action', action, entry)"
            >
              <component :is="ACTIONS[action].icon" :size="16" />
            </button>
          </div>
        </div>
      </div>

      <div v-if="entries.length === 0 && !loading" class="empty-directory">
        <template v-if="totalCount === 0">
          <Folder :size="48" style="opacity: 0.2" />
          <p>This directory is empty</p>
        </template>
        <template v-else>
          <Search :size="48" style="opacity: 0.2" />
          <p>No matching files</p>
        </template>
      </div>
    </div>
  </div>
</template>

<style scoped>
.explorer-content {
  flex: 1;
  display: flex;
  flex-direction: column;
  padding: 0;
  overflow: hidden;
  position: relative;
}

.table-header,
.entry-row {
  display: grid;
  grid-template-columns: 1fr 60px 100px var(--actions-col);
  min-width: 0;
  gap: 16px;
}

.table-header {
  padding: 8px 16px;
  background: rgba(255, 255, 255, 0.02);
  border-bottom: 1px solid var(--border-color);
  font-weight: 600;
  font-size: 0.75rem;
  color: var(--text-secondary);
}

.entry-row {
  padding: 4px 16px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.03);
  align-items: center;
  transition: background 0.2s;
  cursor: pointer;
  font-size: 0.8125rem;
}

@media (max-width: 1100px) {
  .table-header,
  .entry-row {
    grid-template-columns: 1fr 60px var(--actions-col);
  }
  .col-date { display: none; }
}

@media (max-width: 750px) {
  .table-header,
  .entry-row {
    grid-template-columns: 1fr var(--actions-col);
  }
  .col-size { display: none; }
}

.entries-list {
  overflow-y: auto;
  flex: 1;
  scrollbar-width: none;
}

.entries-list::-webkit-scrollbar {
  display: none;
}

.entry-row:hover {
  background: rgba(255, 255, 255, 0.03);
}

.col-name {
  display: flex;
  align-items: center;
  gap: 12px;
  overflow: hidden;
  min-width: 0;
}

.entry-name {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-weight: 500;
  flex: 0 1 auto;
  min-width: 0;
}

.entry-tags {
  display: flex;
  gap: 4px;
  overflow: hidden;
  mask-image: linear-gradient(to right, black 85%, transparent 100%);
  flex: 1;
  min-width: 0;
}

.tag-pill {
  font-size: 0.65rem;
  padding: 2px 6px;
  background: rgba(59, 130, 246, 0.15);
  color: var(--accent-color);
  border-radius: 4px;
  white-space: nowrap;
  border: 1px solid rgba(59, 130, 246, 0.2);
}

.entry-icon.folder { color: #f59e0b; }
.entry-icon.symlink { color: #06b6d4; }
.entry-icon.file { color: var(--text-secondary); }

.entry-thumbnail-container {
  width: 18px;
  height: 18px;
  display: flex;
  align-items: center;
  justify-content: center;
  position: relative;
}

.entry-thumbnail {
  width: 100%;
  height: 100%;
  object-fit: cover;
  border-radius: 2px;
}

.col-size, .col-date {
  font-family: 'JetBrains Mono', monospace;
  font-size: 0.75rem;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  text-align: right;
}

.action-buttons {
  display: flex;
  gap: 4px;
  opacity: 0;
  transition: opacity 0.2s;
  justify-content: flex-end;
  visibility: hidden;
}

.entry-row:hover .action-buttons {
  opacity: 1;
  visibility: visible;
}

@media (max-width: 750px) {
  .action-buttons {
    opacity: 1;
    visibility: visible;
  }
}

.btn-icon-sm {
  padding: 6px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.2s;
  display: inline-flex;
  text-decoration: none;
}

.btn-icon-sm:hover {
  background: rgba(59, 130, 246, 0.1);
  color: var(--accent-color);
  border-color: var(--accent-color);
}

.btn-icon-sm.danger:hover {
  background: rgba(239, 68, 68, 0.1);
  color: #ef4444;
  border-color: rgba(239, 68, 68, 0.3);
}

.empty-directory {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 100px;
  gap: 16px;
  color: var(--text-secondary);
}

.loading-overlay {
  position: absolute;
  inset: 0;
  background: rgba(0, 0, 0, 0.2);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 10;
  backdrop-filter: blur(2px);
}

.spinner {
  width: 32px;
  height: 32px;
  border: 3px solid rgba(255, 255, 255, 0.1);
  border-top-color: var(--accent-color);
  border-radius: 50%;
  animation: spin 1s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}
</style>
