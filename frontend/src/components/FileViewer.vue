<script setup lang="ts">
import { ref, onMounted, computed } from 'vue'
import { CircleExclamationPoint, Eye, Edit3, FileText, LoaderCircle, Save } from '@lucide/vue'
import 'highlight.js/styles/github-dark.css'
import { storageService } from '../services/storage'
import { useAuth } from '../composables/useAuth'
import { useTags } from '../composables/useTags'
import { isMarkdownPath, renderTextPreview } from '../utils/highlight'
import TagDialog from './TagDialog.vue'
import FileMetaPanel from './FileMetaPanel.vue'
import TextContentPane from './viewer/TextContentPane.vue'
import ViewerHeader from './viewer/ViewerHeader.vue'
import type { Storage, DirectoryEntry } from '../types'

const { user } = useAuth()

const props = defineProps<{
  storage: Storage
  entry: DirectoryEntry
  readOnly?: boolean  // Force read-only mode (e.g., share without write permission)
}>()

const emit = defineEmits(['close', 'tags-updated'])

const content = ref('')
const originalContent = ref('')
const mode = ref<'preview' | 'edit'>('preview')
const loading = ref(true)
const saving = ref(false)
const error = ref<string | null>(null)
const isFullscreen = ref(false)
const showMeta = ref(false)

const canEdit = computed(() => !props.readOnly)

const isMarkdown = computed(() => isMarkdownPath(props.entry.path))

const highlightedContent = computed(() => renderTextPreview(props.entry.path, content.value))

const isDirty = computed(() => {
  return content.value !== originalContent.value
})

const fetchContent = async () => {
  try {
    loading.value = true
    error.value = null
    const text = await storageService.getFileContent(props.storage.id, props.entry.path)
    content.value = text
    originalContent.value = text
    // Default to preview mode for all text files if they have content
    mode.value = text.length > 0 ? 'preview' : 'edit'
  } catch (err: any) {
    error.value = 'Failed to load file content: ' + err.message
  } finally {
    loading.value = false
  }
}

const handleSave = async () => {
  if (!canEdit.value) return
  try {
    saving.value = true
    error.value = null
    await storageService.updateFileContent(props.storage.id, props.entry.path, content.value)
    originalContent.value = content.value
  } catch (err: any) {
    error.value = 'Failed to save file: ' + err.message
  } finally {
    saving.value = false
  }
}

onMounted(() => {
  fetchContent()
})

const { getTagName, fetchTags } = useTags()
const showTagsModal = ref(false)

const handleTagsUpdated = (newTags: number[]) => {
  emit('tags-updated', newTags)
}

onMounted(fetchTags)
</script>

<template>
  <div class="file-viewer-overlay" :class="{ fullscreen: isFullscreen }" @click.self="emit('close')">
    <div class="file-viewer-container glass-panel fade-in">
      <ViewerHeader
        v-model:show-meta="showMeta"
        v-model:fullscreen="isFullscreen"
        :entry="entry"
        :tag-name="getTagName"
        :is-admin="!!user?.admin"
        @tags="showTagsModal = true"
        @close="emit('close')"
      >
        <template #icon><FileText :size="20" class="file-icon" /></template>
        <template #actions>
          <div class="mode-switcher glass-panel">
            <button class="mode-btn" :class="{ active: mode === 'preview' }" @click="mode = 'preview'">
              <Eye :size="16" />
              <span>Preview</span>
            </button>
            <button v-if="canEdit" class="mode-btn" :class="{ active: mode === 'edit' }" @click="mode = 'edit'">
              <Edit3 :size="16" />
              <span>Edit</span>
            </button>
          </div>

          <button v-if="canEdit" class="btn-primary" :disabled="!isDirty || saving" @click="handleSave">
            <LoaderCircle v-if="saving" :size="16" class="spin" />
            <Save v-else :size="16" />
            <span>{{ saving ? 'Saving...' : 'Save' }}</span>
          </button>
        </template>
      </ViewerHeader>

      <div class="viewer-body" :class="{ 'with-sidebar': showMeta }">
        <div class="body-content">
          <div v-if="loading" class="body-loading">
            <div class="spinner"></div>
            <p>Loading content...</p>
          </div>

          <div v-else-if="error" class="body-error">
            <CircleExclamationPoint :size="48" class="error-icon" />
            <p>{{ error }}</p>
            <button class="btn-secondary" @click="fetchContent">Retry</button>
          </div>

          <TextContentPane
            v-else
            v-model="content"
            :mode="mode"
            :is-markdown="isMarkdown"
            :html="highlightedContent"
          />
        </div>

        <aside v-if="showMeta" class="meta-sidebar">
          <FileMetaPanel :entry="entry" />
        </aside>
      </div>

      <footer class="viewer-footer">
        <div class="status-info">
          <span v-if="isDirty" class="dirty-indicator">Unsaved changes</span>
          <span v-else class="saved-indicator">All changes saved</span>
        </div>
        <div class="editor-stats">
          <span>{{ content.length }} characters</span>
          <span>{{ content.split(/\s+/).filter(s => s).length }} words</span>
        </div>
      </footer>
    </div>

    <!-- Tags Dialog -->
    <TagDialog
      v-if="showTagsModal"
      :storage="storage"
      :entry="entry"
      @close="showTagsModal = false"
      @updated="handleTagsUpdated"
    />
  </div>
</template>

<style scoped>
.file-viewer-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.8);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 2000;
  padding: 40px;
  backdrop-filter: blur(8px);
  transition: all 0.3s ease;
}

.file-viewer-overlay.fullscreen {
  padding: 0;
}

.file-viewer-container {
  width: 100%;
  max-width: 1200px;
  height: 100%;
  max-height: 90vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-shadow: 0 25px 50px -12px rgba(0, 0, 0, 0.5);
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}

.fullscreen .file-viewer-container {
  max-width: 100%;
  max-height: 100%;
  border-radius: 0;
}

.mode-switcher {
  display: flex;
  padding: 4px;
  border-radius: 8px;
}

.mode-btn {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px;
  border-radius: 6px;
  background: none;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  font-size: 0.875rem;
  font-weight: 500;
  transition: all 0.2s;
}

.mode-btn:hover {
  color: var(--text-primary);
  background: rgba(255, 255, 255, 0.05);
}

.mode-btn.active {
  background: rgba(59, 130, 246, 0.1);
  color: var(--accent-color);
}

.btn-primary {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 16px;
  background: var(--accent-color);
  border: none;
  border-radius: 8px;
  color: white;
  cursor: pointer;
  font-weight: 500;
  transition: all 0.2s;
}

.btn-primary:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.spin {
  animation: spin 1s linear infinite;
}

.viewer-body {
  flex: 1;
  overflow: hidden;
  position: relative;
  background: rgba(0, 0, 0, 0.2);
  display: flex;
}

.body-content {
  flex: 1;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.meta-sidebar {
  width: 280px;
  flex-shrink: 0;
  background: rgba(15, 15, 25, 0.95);
  border-left: 1px solid var(--border-color);
  overflow-y: auto;
}

.body-loading, .body-error {
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 16px;
}

.spinner {
  width: 40px;
  height: 40px;
  border: 3px solid rgba(255, 255, 255, 0.1);
  border-top-color: var(--accent-color);
  border-radius: 50%;
  animation: spin 1s linear infinite;
}

.error-icon {
  color: #ef4444;
}

.viewer-footer {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 8px 24px;
  background: rgba(255, 255, 255, 0.02);
  border-top: 1px solid var(--border-color);
  font-size: 0.75rem;
  color: var(--text-secondary);
}

.dirty-indicator { color: #f59e0b; }
.saved-indicator { color: #10b981; }

.editor-stats {
  display: flex;
  gap: 16px;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

.btn-secondary {
  padding: 8px 16px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  border-radius: 8px;
  color: var(--text-primary);
  cursor: pointer;
}
</style>
