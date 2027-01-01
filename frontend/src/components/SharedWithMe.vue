<script setup lang="ts">
import { ref, onMounted, computed } from 'vue'
import { Share2, FolderPlus, FilePlus } from '@lucide/vue'
import { storageService } from '../services/storage'
import { useTags } from '../composables/useTags'
import { useEntryFilter } from '../composables/useEntryFilter'
import { useRoutedDirectory } from '../composables/useRoutedDirectory'
import type { DirectoryEntry, Shared, Storage } from '../types'
import { getBasename, isViewableAsText, isMediaFile } from '../utils/file'
import { shareStoragePath, shareRelativePath, sharedFileEntry } from '../utils/share'
import MediaViewer from './MediaViewer.vue'
import FileViewer from './FileViewer.vue'
import TagDialog from './TagDialog.vue'
import PathBreadcrumbs from './explorer/PathBreadcrumbs.vue'
import EntryFilterBar from './explorer/EntryFilterBar.vue'
import EntryList, { type EntryAction } from './explorer/EntryList.vue'
import EntryNameDialog from './explorer/EntryNameDialog.vue'
import ConfirmDeleteDialog from './explorer/ConfirmDeleteDialog.vue'
import ShareSelector from './explorer/ShareSelector.vue'
import InlineRename from './explorer/InlineRename.vue'

const entries = ref<DirectoryEntry[]>([])
const loading = ref(false)
const error = ref<string | null>(null)
const selectedFile = ref<DirectoryEntry | null>(null)
const selectedMediaFile = ref<DirectoryEntry | null>(null)
const entryForTags = ref<DirectoryEntry | null>(null)

// Write operation state
const createType = ref<'Directory' | 'File' | null>(null)
const creating = ref(false)

const entryToRename = ref<DirectoryEntry | null>(null)
const newName = ref('')
const renaming = ref(false)

const entryToDelete = ref<DirectoryEntry | null>(null)
const deleting = ref(false)

const { allTags, fetchTags, getTagName } = useTags()
const { filterName, filterTags, toggleFilterTag, visibleEntries } = useEntryFilter(entries)

const fetchEntries = async () => {
  if (!selectedShare.value) return

  try {
    loading.value = true
    error.value = null
    if (isFileShare.value) {
      entries.value = [await sharedFileEntry(selectedShare.value)]
      return
    }
    const response = await storageService.listDirectory(
      selectedShare.value.storage_id,
      storagePath(currentPath.value),
    )
    entries.value = response.entries
  } catch (err: any) {
    error.value = 'Failed to load directory: ' + err.message
  } finally {
    loading.value = false
  }
}

const {
  roots: shares,
  selected: selectedShare,
  currentPath,
  pathSegments,
  setRoots,
  selectRoot,
  navigateTo,
  navigateUp,
} = useRoutedDirectory<Shared>('shared', 'shareId', fetchEntries)

const canWrite = computed(() => selectedShare.value?.can_write ?? false)
// A shared file has no directory to list or create entries in.
const isFileShare = computed(() => selectedShare.value?.entry_type === 'File')
const rowActions = computed<EntryAction[]>(() =>
  canWrite.value && !isFileShare.value ? ['rename', 'tags', 'delete'] : [],
)

// FileViewer, MediaViewer and TagDialog address the file by storage id only.
const shareStorage = computed<Storage>(() => ({
  id: selectedShare.value?.storage_id ?? '',
  name: '',
  path: '',
  default_user: '',
  default_group: '',
  ignore_patterns: '',
  backend: 'local',
  dlna: false,
  follow_external_symlinks: false
}))

// Route and breadcrumbs are relative to the share root (utils/share.ts).
const storagePath = (relative: string) => shareStoragePath(selectedShare.value?.path ?? '', relative)

const fetchShares = async () => {
  try {
    loading.value = true
    error.value = null
    setRoots(await storageService.getSharesWithMe())
  } catch (err: any) {
    error.value = 'Failed to load shares: ' + err.message
  } finally {
    loading.value = false
  }
}

const handleEntryClick = (entry: DirectoryEntry) => {
  if (entry.entry_type === 'Directory' || (entry.entry_type === 'Symlink' && !isMediaFile(entry.path) && !isViewableAsText(entry.path))) {
    navigateTo(shareRelativePath(selectedShare.value?.path ?? '', entry.path))
  } else if (isViewableAsText(entry.path)) {
    selectedFile.value = entry
  } else if (isMediaFile(entry.path)) {
    selectedMediaFile.value = entry
  }
}

const handleAction = (action: EntryAction, entry: DirectoryEntry) => {
  if (action === 'rename') {
    entryToRename.value = entry
    newName.value = getBasename(entry.path)
  } else if (action === 'tags') {
    entryForTags.value = entry
  } else if (action === 'delete') {
    entryToDelete.value = entry
  }
}

// Reflect tag changes made inside FileViewer back into the entries list and
// the currently-selected file ref (which FileViewer renders).
const handleViewerTagsUpdated = (newTags: string[]) => {
  if (!selectedFile.value) return
  const path = selectedFile.value.path
  selectedFile.value.tags = newTags
  const entry = entries.value.find(e => e.path === path)
  if (entry) {
    entry.tags = newTags
  }
}

const handleCreate = async (name: string) => {
  if (!selectedShare.value || !createType.value) return

  try {
    creating.value = true
    const path = currentPath.value ? `${currentPath.value}/${name}` : name
    await storageService.createEntry(selectedShare.value.storage_id, storagePath(path), createType.value)
    createType.value = null
    await fetchEntries()
  } catch (err: any) {
    alert('Failed to create: ' + err.message)
  } finally {
    creating.value = false
  }
}

const cancelRename = () => {
  entryToRename.value = null
  newName.value = ''
}

const handleRename = async () => {
  if (!selectedShare.value || !entryToRename.value || !newName.value.trim()) return

  try {
    renaming.value = true
    const parentPath = entryToRename.value.path.split('/').slice(0, -1).join('/')
    const newPath = parentPath ? `${parentPath}/${newName.value.trim()}` : newName.value.trim()
    await storageService.renameEntry(selectedShare.value.storage_id, entryToRename.value.path, newPath)
    cancelRename()
    await fetchEntries()
  } catch (err: any) {
    alert('Failed to rename: ' + err.message)
  } finally {
    renaming.value = false
  }
}

const handleDelete = async () => {
  if (!selectedShare.value || !entryToDelete.value) return

  try {
    deleting.value = true
    await storageService.removeEntry(selectedShare.value.storage_id, entryToDelete.value.path)
    entryToDelete.value = null
    await fetchEntries()
  } catch (err: any) {
    alert('Failed to delete: ' + err.message)
  } finally {
    deleting.value = false
  }
}

const handleTagsUpdated = (newTags: string[]) => {
  if (entryForTags.value) {
    entryForTags.value.tags = newTags
  }
}

onMounted(() => {
  fetchShares()
  fetchTags()
})
</script>

<template>
  <div class="shared-explorer">
    <div class="explorer-header">
      <ShareSelector :shares="shares" :selected="selectedShare" @select="selectRoot" />

      <PathBreadcrumbs :segments="pathSegments" root-title="Share Root" @navigate="navigateTo">
        <template #root-icon><Share2 :size="18" /></template>
      </PathBreadcrumbs>

      <div v-if="canWrite && !isFileShare" class="write-actions">
        <button class="btn-icon glass-panel" @click="createType = 'Directory'" title="New Folder">
          <FolderPlus :size="18" />
        </button>
        <button class="btn-icon glass-panel" @click="createType = 'File'" title="New File">
          <FilePlus :size="18" />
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

    <div v-if="shares.length === 0 && !loading" class="empty-state glass-panel fade-in">
      <Share2 :size="48" style="opacity: 0.3" />
      <p>No files have been shared with you yet.</p>
      <span class="tip">When someone shares a file or folder with you, it will appear here.</span>
    </div>

    <div v-else-if="error" class="error-state glass-panel fade-in">
      <p>{{ error }}</p>
      <button @click="fetchEntries" class="btn-primary">Retry</button>
    </div>

    <EntryList
      v-else
      :storage-id="selectedShare?.storage_id ?? ''"
      :entries="visibleEntries"
      :total-count="entries.length"
      :loading="loading"
      :show-parent="!!currentPath"
      :actions="rowActions"
      :tag-name="getTagName"
      @open="handleEntryClick"
      @up="navigateUp"
      @action="handleAction"
    >
      <template #name="{ entry }">
        <template v-if="entryToRename?.path === entry.path">
          <InlineRename v-model="newName" :busy="renaming" @save="handleRename" @cancel="cancelRename" />
        </template>
        <span v-else class="entry-name">{{ getBasename(entry.path) }}</span>
      </template>
    </EntryList>

    <FileViewer
      v-if="selectedFile && selectedShare"
      :storage="shareStorage"
      :entry="selectedFile"
      :read-only="!canWrite"
      @close="selectedFile = null"
      @tags-updated="handleViewerTagsUpdated"
    />

    <MediaViewer
      v-if="selectedMediaFile && selectedShare"
      :storage="shareStorage"
      :entry="selectedMediaFile"
      :can-write="canWrite"
      @close="selectedMediaFile = null"
    />

    <TagDialog
      v-if="entryForTags && selectedShare"
      :storage="shareStorage"
      :entry="entryForTags"
      @close="entryForTags = null"
      @updated="handleTagsUpdated"
    />

    <EntryNameDialog
      v-if="createType"
      :title="createType === 'Directory' ? 'Create Folder' : 'Create File'"
      :placeholder="createType === 'Directory' ? 'New folder' : 'filename.txt'"
      :submitting="creating"
      submit-label="Create"
      submitting-label="Creating..."
      @close="createType = null"
      @submit="handleCreate"
    />

    <ConfirmDeleteDialog
      v-if="entryToDelete"
      :entry="entryToDelete"
      :deleting="deleting"
      @close="entryToDelete = null"
      @confirm="handleDelete"
    />
  </div>
</template>

<style scoped>
.shared-explorer {
  display: flex;
  flex-direction: column;
  gap: 20px;
  height: 100%;
}

.explorer-header {
  display: flex;
  gap: 16px;
  align-items: center;
}

.write-actions {
  display: flex;
  gap: 8px;
}

.btn-icon {
  padding: 8px;
  border-radius: 6px;
  color: var(--text-secondary);
  display: flex;
  align-items: center;
  justify-content: center;
}

.btn-icon:hover {
  color: var(--text-primary);
}

.entry-name {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-weight: 500;
  flex: 0 1 auto;
  min-width: 0;
}

.empty-state, .error-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 80px;
  text-align: center;
  gap: 16px;
}

.tip {
  font-size: 0.85rem;
  color: var(--text-secondary);
}
</style>
