<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { Database, SquarePen, Trash, X, Plus, Scan } from '@lucide/vue'
import { storageService } from '../services/storage'
import { userService } from '../services/user'
import { groupService } from '../services/group'
import { useEditDialog } from '../composables/useEditDialog'
import { errorMessage } from '../utils/errors'
import UserSelect from './UserSelect.vue'
import GroupSelect from './GroupSelect.vue'
import EditDialog from './EditDialog.vue'
import StorageS3Fields from './StorageS3Fields.vue'
import {
  blankStorageForm,
  createStorageRequest,
  storageFormChecks,
  storageLocation,
  storageToForm,
  updateStorageRequest,
} from '../utils/storageForm'
import type { Storage, User, Group } from '../types'

const storages = ref<Storage[]>([])
const users = ref<User[]>([])
const groups = ref<Group[]>([])
const loading = ref(true)
const error = ref<string | null>(null)
const success = ref<string | null>(null)
const scanningId = ref<string | null>(null)

const dialog = useEditDialog(() => blankStorageForm())
const { form: formData, errors: formErrors, submitting } = dialog

const fetchData = async () => {
  try {
    loading.value = true
    error.value = null
    const [storagesRes, usersRes, groupsRes] = await Promise.all([
      storageService.getStorages(),
      userService.getUsers(),
      groupService.getGroups()
    ])
    storages.value = storagesRes
    users.value = usersRes
    groups.value = groupsRes
  } catch (err: unknown) {
    error.value = errorMessage(err)
  } finally {
    loading.value = false
  }
}

const getUserName = (id: string) => {
  const user = users.value.find(u => u.id === id)
  return user ? user.name : `ID: ${id}`
}

const getGroupName = (id: string) => {
  const group = groups.value.find(g => g.id === id)
  return group ? group.name : `ID: ${id}`
}

// The storage being edited (null when creating): its backend is fixed and its
// S3 settings tell which ones changed.
const editing = ref<Storage | null>(null)

const openCreateModal = () => {
  editing.value = null
  dialog.openCreate(blankStorageForm(users.value[0]?.id ?? '', groups.value[0]?.id ?? ''))
}

const openEditModal = (storage: Storage) => {
  editing.value = storage
  dialog.openEdit(storage.id, storageToForm(storage))
}

const handleSubmit = async () => {
  const f = formData.value
  if (!dialog.validate(storageFormChecks(f, editing.value === null))) return

  try {
    submitting.value = true
    error.value = null

    // An S3 connection failure comes back as a 422 with the reason (never the secret).
    if (editing.value === null) {
      await storageService.createStorage(createStorageRequest(f))
    } else {
      await storageService.updateStorage(editing.value.id, updateStorageRequest(f, editing.value))
    }

    await fetchData()
    dialog.close()
  } catch (err: unknown) {
    error.value = errorMessage(err)
  } finally {
    submitting.value = false
  }
}

const deleteStorage = async (storageId: string, name: string) => {
  if (!confirm(`Are you sure you want to delete storage "${name}"?`)) {
    return
  }
  
  try {
    error.value = null
    await storageService.deleteStorage(storageId)
    await fetchData()
  } catch (err: unknown) {
    error.value = errorMessage(err)
  }
}

// POST /api/storage/{id}/scan — discover files and queue hashing/metadata extraction
// (listings are side-effect free, so discovery is an explicit action now).
const scanStorage = async (storageId: string) => {
  try {
    scanningId.value = storageId
    error.value = null
    const summary = await storageService.scanStorage(storageId)
    success.value = `Scan complete: ${summary.created} new entr${summary.created === 1 ? 'y' : 'ies'}, ${summary.queued} file${summary.queued === 1 ? '' : 's'} queued for processing`
    setTimeout(() => (success.value = null), 6000)
  } catch (err: unknown) {
    error.value = errorMessage(err)
  } finally {
    scanningId.value = null
  }
}

onMounted(() => {
  fetchData()
})
</script>

<template>
  <div class="management">
    <div class="area-header">
      <div>
        <h2>Storage Management</h2>
        <p>Manage storage locations and configurations.</p>
      </div>
      <button class="btn-primary" @click="openCreateModal">
        <Plus :size="18" />
        <span>Create Storage</span>
      </button>
    </div>
    
    <div v-if="error" class="error-banner glass-panel">
      <p>{{ error }}</p>
      <button @click="error = null" class="btn-icon">
        <X :size="16" />
      </button>
    </div>
    
    <div v-if="success" class="success-banner glass-panel">
      <p>{{ success }}</p>
      <button @click="success = null" class="btn-icon">
        <X :size="16" />
      </button>
    </div>
    
    <div v-if="loading" class="loading-state">
      <div class="spinner"></div>
      <p>Loading storages...</p>
    </div>
    
    <div v-else class="management-table glass-panel">
      <table v-if="storages.length > 0">
        <thead>
          <tr>
            <th>Name</th>
            <th>Location</th>
            <th>Description</th>
            <th>Default User</th>
            <th>Default Group</th>
            <th>DLNA</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="storage in storages" :key="storage.id">
            <td>
              <div class="name-cell">
                <Database :size="16" />
                <span>{{ storage.name }}</span>
              </div>
            </td>
            <td>
              <span class="mono path">{{ storageLocation(storage) }}</span>
            </td>
            <td>
              <span class="description">{{ storage.description || '-' }}</span>
            </td>
            <td>
              <span class="badge">{{ getUserName(storage.default_user) }}</span>
            </td>
            <td>
              <span class="badge">{{ getGroupName(storage.default_group) }}</span>
            </td>
            <td>
              <span
                :class="['badge', storage.dlna ? 'success' : 'muted']"
                :title="storage.dlna ? 'Exposed read-only to the LAN over UPnP/DLNA' : 'Not exposed over UPnP/DLNA'"
              >
                {{ storage.dlna ? 'On' : 'Off' }}
              </span>
            </td>
            <td>
              <div class="actions">
                <button
                  v-if="storage.backend === 'local'"
                  class="btn-icon"
                  :disabled="scanningId === storage.id"
                  @click="scanStorage(storage.id)"
                  :title="scanningId === storage.id ? 'Scanning…' : 'Scan storage for new files'"
                >
                  <Scan :size="16" :class="{ spinning: scanningId === storage.id }" />
                </button>
                <button class="btn-icon" @click="openEditModal(storage)" title="Edit storage">
                  <SquarePen :size="16" />
                </button>
                <button class="btn-icon danger" @click="deleteStorage(storage.id, storage.name)" title="Delete storage">
                  <Trash :size="16" />
                </button>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
      
      <div v-if="storages.length === 0" class="empty-state">
        <Database :size="48" style="opacity: 0.3" />
        <p>No storage locations found.</p>
      </div>
    </div>
    
    <EditDialog
      v-if="dialog.open.value"
      :title="dialog.editingId.value === null ? 'Create Storage' : 'Edit Storage'"
      :submitting="submitting"
      max-width="600px"
      @close="dialog.close"
      @submit="handleSubmit"
    >
      <div class="form-group">
        <label for="name">Name *</label>
        <input
          id="name"
          v-model="formData.name"
          type="text"
          placeholder="Storage name"
          :class="{ error: formErrors.name }"
        />
        <span v-if="formErrors.name" class="error-message">{{ formErrors.name }}</span>
      </div>
      
      <div class="form-group">
        <label for="backend">Backend</label>
        <select id="backend" v-model="formData.backend" :disabled="editing !== null">
          <option value="local">Local directory</option>
          <option value="s3">S3 (MinIO, Garage)</option>
        </select>
      </div>

      <StorageS3Fields
        v-if="formData.backend === 's3'"
        v-model="formData.s3"
        :errors="formErrors"
        :editing="editing !== null"
      />

      <div v-else class="form-group">
        <label for="path">Path *</label>
        <input
          id="path"
          v-model="formData.path"
          type="text"
          placeholder="/path/to/storage"
          :class="{ error: formErrors.path }"
        />
        <span v-if="formErrors.path" class="error-message">{{ formErrors.path }}</span>
      </div>
      
      <div class="form-group">
        <label for="description">Description</label>
        <textarea
          id="description"
          v-model="formData.description"
          placeholder="Optional description"
          rows="3"
        ></textarea>
      </div>
      
      <div class="form-row">
        <div class="form-group">
          <label>Default User *</label>
          <UserSelect 
            v-model="formData.default_user" 
            :error="formErrors.default_user" 
          />
        </div>
        
        <div class="form-group">
          <label>Default Group *</label>
          <GroupSelect 
            v-model="formData.default_group" 
            :error="formErrors.default_group" 
          />
        </div>
      </div>

      <div v-if="formData.backend === 'local'" class="form-group checkbox">
        <label>
          <input type="checkbox" v-model="formData.follow_external_symlinks" />
          <span>Follow symlinks outside the storage</span>
        </label>
        <p class="hint warning">
          Warning: a symlink may then lead anywhere on the server. Everything the server user can
          read and write becomes readable and writable through this storage — by its owner, its
          group and everyone it is shared with.
        </p>
      </div>

      <div class="form-group checkbox">
        <label>
          <input type="checkbox" v-model="formData.dlna" />
          <span>DLNA</span>
        </label>
        <p class="hint">
          When the DLNA server is enabled, this storage is exposed read-only, without a password,
          to everyone on the LAN.
        </p>
      </div>
    </EditDialog>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
<style scoped>
.path {
  font-size: 0.875rem;
}

.form-group select {
  padding: 10px 12px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  border-radius: 8px;
  color: var(--text-primary);
  font-size: 0.875rem;
}

.hint {
  margin: 0;
  font-size: 0.75rem;
  color: var(--text-secondary);
}

.hint.warning {
  color: var(--danger-color);
}
</style>
