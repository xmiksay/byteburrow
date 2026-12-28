<script setup lang="ts">
import { ref, onMounted, computed } from 'vue'
import { HardDrive, FilePlus, FolderPlus } from '@lucide/vue'
import { storageService } from '../services/storage'
import { useAuth } from '../composables/useAuth'
import { useTags } from '../composables/useTags'
import { useEntryFilter } from '../composables/useEntryFilter'
import { useRoutedDirectory } from '../composables/useRoutedDirectory'
import type { Storage, DirectoryEntry } from '../types'
import { getBasename, isViewableAsText, isMediaFile } from '../utils/file'
import FileViewer from './FileViewer.vue'
import MediaViewer from './MediaViewer.vue'
import ShareDialog from './ShareDialog.vue'
import TagDialog from './TagDialog.vue'
import PathBreadcrumbs from './explorer/PathBreadcrumbs.vue'
import EntryFilterBar from './explorer/EntryFilterBar.vue'
import EntryList, { type EntryAction } from './explorer/EntryList.vue'
import EntryNameDialog from './explorer/EntryNameDialog.vue'

const { user } = useAuth()

const entries = ref<DirectoryEntry[]>([])
const loading = ref(false)
const error = ref<string | null>(null)
const selectedFile = ref<DirectoryEntry | null>(null)
const selectedMediaFile = ref<DirectoryEntry | null>(null)

// Create/rename dialog
const nameDialog = ref<'create-file' | 'create-folder' | 'rename' | null>(null)
const itemToRename = ref<DirectoryEntry | null>(null)
const submitting = ref(false)

const entryToTag = ref<DirectoryEntry | null>(null)
const entryToShare = ref<DirectoryEntry | null>(null)

const { allTags, fetchTags, getTagName } = useTags()
const { filterName, filterTags, toggleFilterTag, visibleEntries } = useEntryFilter(entries)

const fetchEntries = async () => {
  if (!selectedStorage.value) return
  try {
    loading.value = true
    error.value = null
    const response = await storageService.listDirectory(selectedStorage.value.id, currentPath.value)
    entries.value = response.entries
  } catch (err: any) {
    error.value = 'Failed to load directory: ' + err.message
  } finally {
    loading.value = false
  }
}

const {
  roots: storages,
  selected: selectedStorage,
  currentPath,
  pathSegments,
  setRoots,
  selectRoot,
  navigateTo,
  navigateUp,
} = useRoutedDirectory<Storage>('files', 'storageId', fetchEntries)

const fetchStorages = async () => {
  try {
    setRoots(await storageService.getStorages())
  } catch (err: any) {
    error.value = 'Failed to load storages: ' + err.message
  }
}

const rowActions = computed<EntryAction[]>(() =>
  ['rename', 'delete', ...(user.value?.admin ? ['tags' as const] : []), 'hash', 'share'],
)

// Reflect tag changes made inside FileViewer back into the entries list and
// the currently-selected file ref (which FileViewer renders).
const handleViewerTagsUpdated = (newTags: number[]) => {
  if (!selectedFile.value) return
  const path = selectedFile.value.path
  selectedFile.value.tags = newTags
  const entry = entries.value.find(e => e.path === path)
  if (entry) {
    entry.tags = newTags
  }
}

onMounted(() => {
  fetchStorages()
  fetchTags()
})

const handleEntryClick = (entry: DirectoryEntry) => {
  if (entry.entry_type === 'Directory' || (entry.entry_type === 'Symlink' && !isMediaFile(entry.path) && !isViewableAsText(entry.path))) {
    navigateTo(entry.path)
  } else if (isViewableAsText(entry.path)) {
    selectedFile.value = entry
  } else if (isMediaFile(entry.path)) {
    selectedMediaFile.value = entry
  }
}

const handleAction = (action: EntryAction, entry: DirectoryEntry) => {
  if (action === 'rename') {
    itemToRename.value = entry
    nameDialog.value = 'rename'
  } else if (action === 'delete') {
    deleteEntry(entry)
  } else if (action === 'tags') {
    entryToTag.value = entry
  } else if (action === 'hash') {
    triggerHash(entry)
  } else {
    entryToShare.value = entry
  }
}

const dialogTitle = computed(() =>
  nameDialog.value === 'create-file' ? 'Create New File'
    : nameDialog.value === 'create-folder' ? 'Create New Folder'
      : 'Rename Entry',
)

const handleNameSubmit = async (name: string) => {
  if (!selectedStorage.value) return
  const storageId = selectedStorage.value.id
  try {
    submitting.value = true
    if (nameDialog.value === 'rename' && itemToRename.value) {
      const entry = itemToRename.value
      const basename = getBasename(entry.path)
      const parent = entry.path.substring(0, entry.path.length - basename.length)
      await storageService.renameEntry(storageId, entry.path, `${parent}${name}`)
    } else {
      const path = currentPath.value ? `${currentPath.value}/${name}` : name
      await storageService.createEntry(storageId, path, nameDialog.value === 'create-folder' ? 'Directory' : 'File')
    }
    await fetchEntries()
    nameDialog.value = null
  } catch (err: any) {
    alert('Operation failed: ' + err.message)
  } finally {
    submitting.value = false
  }
}

const triggerHash = async (entry: DirectoryEntry) => {
  if (!selectedStorage.value) return
  try {
    await storageService.triggerHash(selectedStorage.value.id, entry.path)
  } catch (err: any) {
    alert('Failed to trigger hash: ' + err.message)
  }
}

const deleteEntry = async (entry: DirectoryEntry) => {
  if (!confirm(`Are you sure you want to delete ${getBasename(entry.path)}?`)) return
  if (!selectedStorage.value) return

  try {
    await storageService.removeEntry(selectedStorage.value.id, entry.path)
    await fetchEntries()
  } catch (err: any) {
    alert('Failed to delete: ' + err.message)
  }
}
</script>

<template>
  <div class="file-explorer">
    <div class="explorer-header">
      <div class="storage-selector glass-panel">
        <HardDrive :size="18" />
        <select
          :value="selectedStorage?.id"
          @change="selectRoot(Number(($event.target as HTMLSelectElement).value))"
          class="storage-select"
        >
          <option v-for="s in storages" :key="s.id" :value="s.id">{{ s.name }}</option>
        </select>
      </div>

      <PathBreadcrumbs :segments="pathSegments" root-title="Root" @navigate="navigateTo">
        <template #root-icon><HardDrive :size="18" /></template>
      </PathBreadcrumbs>

      <div class="header-actions">
        <button class="btn-secondary" @click="nameDialog = 'create-file'" title="New File">
          <FilePlus :size="18" />
          <span>New File</span>
        </button>
        <button class="btn-secondary" @click="nameDialog = 'create-folder'" title="New Folder">
          <FolderPlus :size="18" />
          <span>New Folder</span>
        </button>
      </div>
    </div>

    <EntryFilterBar
      v-if="entries.length > 0 || allTags.length > 0"
      v-model:name="filterName"
      :all-tags="allTags"
      :active-tags="filterTags"
      @toggle-tag="toggleFilterTag"
    />

    <div v-if="error" class="error-state glass-panel fade-in">
      <p>{{ error }}</p>
      <button @click="fetchEntries" class="btn-primary">Retry</button>
    </div>

    <EntryList
      v-else
      :storage-id="selectedStorage?.id ?? 0"
      :entries="visibleEntries"
      :total-count="entries.length"
      :loading="loading"
      :show-parent="!!currentPath"
      :actions="rowActions"
      :tag-name="getTagName"
      actions-width="170px"
      @open="handleEntryClick"
      @up="navigateUp"
      @action="handleAction"
    />

    <FileViewer
      v-if="selectedFile && selectedStorage"
      :storage="selectedStorage"
      :entry="selectedFile"
      @close="selectedFile = null"
      @tags-updated="handleViewerTagsUpdated"
    />

    <MediaViewer
      v-if="selectedMediaFile && selectedStorage"
      :storage="selectedStorage"
      :entry="selectedMediaFile"
      @close="selectedMediaFile = null"
    />

    <EntryNameDialog
      v-if="nameDialog"
      :title="dialogTitle"
      :placeholder="nameDialog === 'create-folder' ? 'Folder name' : 'File name'"
      :initial-name="nameDialog === 'rename' && itemToRename ? getBasename(itemToRename.path) : ''"
      :submitting="submitting"
      :trim="false"
      @close="nameDialog = null"
      @submit="handleNameSubmit"
    />

    <TagDialog
      v-if="entryToTag && selectedStorage"
      :storage="selectedStorage"
      :entry="entryToTag"
      submit-label="Update Tags"
      submitting-label="Updating..."
      @close="entryToTag = null"
      @updated="fetchEntries"
    />

    <ShareDialog
      v-if="entryToShare && selectedStorage"
      :storage="selectedStorage"
      :entry="entryToShare"
      @close="entryToShare = null"
    />
  </div>
</template>

<style scoped>
.file-explorer {
  display: flex;
  flex-direction: column;
  gap: 20px;
  height: 100%;
}

.explorer-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 0 4px;
  gap: 8px;
  border-bottom: 1px solid var(--border-color);
}

.storage-selector {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 16px;
  min-width: 200px;
}

.storage-select {
  background: none;
  border: none;
  color: var(--text-primary);
  font-weight: 500;
  outline: none;
  width: 100%;
  cursor: pointer;
}

.storage-select option {
  background: #1a1a1a;
  color: white;
}

.header-actions {
  display: flex;
  gap: 12px;
}

.btn-secondary {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 16px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  border-radius: 8px;
  color: var(--text-primary);
  font-weight: 500;
  cursor: pointer;
  transition: all 0.2s;
  white-space: nowrap;
}

.btn-secondary:hover {
  background: rgba(255, 255, 255, 0.1);
  border-color: var(--text-secondary);
}

.error-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 80px;
  text-align: center;
  gap: 16px;
}
</style>
