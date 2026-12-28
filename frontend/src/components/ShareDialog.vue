<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { storageService } from '../services/storage'
import { userService } from '../services/user'
import { groupService } from '../services/group'
import { currentExpiry } from '../utils/shareExpiry'
import { getBasename } from '../utils/file'
import { newShareSettings, shareSettingsOf, sharePayload } from '../utils/shareSettings'
import type { Storage, DirectoryEntry, Shared, User, Group } from '../types'
import ShareModal from './share/ShareModal.vue'
import ShareSettingsForm from './share/ShareSettingsForm.vue'
import EntryShareList from './share/EntryShareList.vue'

const props = defineProps<{
  storage: Storage
  entry: DirectoryEntry
}>()

const emit = defineEmits(['close'])

const shares = ref<Shared[]>([])
const loading = ref(true)
const submitting = ref(false)
const settings = ref(newShareSettings())
const editingShareId = ref<number | null>(null)
const allUsers = ref<User[]>([])
const allGroups = ref<Group[]>([])
// The expiry of the share being edited, shown next to the field.
const editingExpiry = computed(() => {
  const share = shares.value.find(s => s.id === editingShareId.value)
  return share ? currentExpiry(share.expires_at) : null
})

const fetchShares = async () => {
  try {
    loading.value = true
    shares.value = await storageService.getShares(props.storage.id, props.entry.path)
  } catch (err) {
    console.error('Failed to fetch shares:', err)
  } finally {
    loading.value = false
  }
}

const loadShareForEditing = (share: Shared) => {
  editingShareId.value = share.id
  settings.value = shareSettingsOf(share)
}

const resetEditor = () => {
  editingShareId.value = null
  settings.value = newShareSettings()
}

const handleShareOrUpdate = async () => {
  try {
    submitting.value = true
    const payload = sharePayload(settings.value)

    if (editingShareId.value) {
      await storageService.updateShare(editingShareId.value, payload)
      // Applied: a second save must not extend the expiry again.
      settings.value.expiresInDays = null
    } else {
      await storageService.shareEntry(props.storage.id, props.entry.path, payload)
    }

    await fetchShares()

    // Reset state after successful share
    if (!editingShareId.value) {
      resetEditor()
    }
  } catch (err: any) {
    alert('Failed to save share: ' + err.message)
  } finally {
    submitting.value = false
  }
}

const deleteShare = async (shareId: number) => {
  try {
    await storageService.deleteShare(shareId)
    await fetchShares()
  } catch (err: any) {
    alert('Failed to delete share: ' + err.message)
  }
}

const getShareTargetNames = (share: Shared) => {
  const users = (share.user_ids ?? []).map(id => allUsers.value.find(u => u.id === id)?.name ?? `User #${id}`)
  const groups = (share.group_ids ?? []).map(id => {
    const g = allGroups.value.find(g => g.id === id)
    return g ? `Group: ${g.name}` : `Group #${id}`
  })
  return [...users, ...groups].join(', ')
}

onMounted(async () => {
  fetchShares()
  // Fetch users and groups for name resolution
  try {
    const [u, g] = await Promise.all([
      userService.getUsers(),
      groupService.getGroups()
    ])
    allUsers.value = u
    allGroups.value = g
  } catch (err) {
    console.error('Failed to fetch metadata:', err)
  }
})
</script>

<template>
  <ShareModal title="Share Entry" :subject="getBasename(entry.path)" :submitting="submitting" @close="emit('close')">
    <ShareSettingsForm
      v-model="settings"
      :editing="editingShareId !== null"
      :current-expiry="editingExpiry"
      :submitting="submitting"
      :submit-label="editingShareId ? 'Update share' : 'Share now'"
      :busy-label="editingShareId ? 'Updating...' : 'Sharing...'"
      @submit="handleShareOrUpdate"
    >
      <button
        v-if="editingShareId"
        class="btn-ghost btn-sm"
        style="margin-top: 8px;"
        @click="resetEditor"
      >
        Create new share instead
      </button>
    </ShareSettingsForm>

    <EntryShareList
      :shares="shares"
      :loading="loading"
      :editing-share-id="editingShareId"
      :target-names="getShareTargetNames"
      @edit="loadShareForEditing"
      @delete="deleteShare"
    />
  </ShareModal>
</template>

<style scoped>
.share-options {
  margin-bottom: 24px;
}

.btn-ghost {
  background: none;
  border: 1px solid transparent;
  color: var(--text-secondary);
  cursor: pointer;
  padding: 4px 8px;
  border-radius: 4px;
  font-size: 0.75rem;
}

.btn-ghost:hover {
  color: var(--text-primary);
  background: rgba(255, 255, 255, 0.05);
}
</style>
