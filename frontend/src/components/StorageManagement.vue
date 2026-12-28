<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { Database, SquarePen, Trash, X, Plus, Scan } from '@lucide/vue'
import { storageService } from '../services/storage'
import { userService } from '../services/user'
import { groupService } from '../services/group'
import { useEditDialog } from '../composables/useEditDialog'
import UserSelect from './UserSelect.vue'
import GroupSelect from './GroupSelect.vue'
import EditDialog from './EditDialog.vue'
import type { Storage, User, Group, CreateStorageRequest } from '../types'

const storages = ref<Storage[]>([])
const users = ref<User[]>([])
const groups = ref<Group[]>([])
const loading = ref(true)
const error = ref<string | null>(null)
const success = ref<string | null>(null)
const scanningId = ref<number | null>(null)

const dialog = useEditDialog(() => ({
  name: '',
  description: '',
  path: '',
  default_user: 1,
  default_group: 1,
}))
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
  } catch (err: any) {
    error.value = err.message
  } finally {
    loading.value = false
  }
}

const getUserName = (id: number) => {
  const user = users.value.find(u => u.id === id)
  return user ? user.name : `ID: ${id}`
}

const getGroupName = (id: number) => {
  const group = groups.value.find(g => g.id === id)
  return group ? group.name : `ID: ${id}`
}

const openCreateModal = () =>
  dialog.openCreate({
    name: '',
    description: '',
    path: '',
    default_user: users.value[0]?.id || 1,
    default_group: groups.value[0]?.id || 1,
  })

const openEditModal = (storage: Storage) =>
  dialog.openEdit(storage.id, {
    name: storage.name,
    description: storage.description || '',
    path: storage.path,
    default_user: storage.default_user,
    default_group: storage.default_group,
  })

const handleSubmit = async () => {
  const f = formData.value
  const valid = dialog.validate([
    ['name', !!f.name.trim(), 'Name is required'],
    ['path', !!f.path.trim(), 'Path is required'],
    ['default_user', f.default_user >= 1, 'Default user is required'],
    ['default_group', f.default_group >= 1, 'Default group is required'],
  ])
  if (!valid) return

  try {
    submitting.value = true
    error.value = null

    // Create and update take the same body.
    const payload: CreateStorageRequest = {
      name: f.name,
      path: f.path,
      default_user: f.default_user,
      default_group: f.default_group,
    }
    if (f.description) {
      payload.description = f.description
    }
    if (dialog.editingId.value === null) {
      await storageService.createStorage(payload)
    } else {
      await storageService.updateStorage(dialog.editingId.value, payload)
    }

    await fetchData()
    dialog.close()
  } catch (err: any) {
    error.value = err.message
  } finally {
    submitting.value = false
  }
}

const deleteStorage = async (storageId: number, name: string) => {
  if (!confirm(`Are you sure you want to delete storage "${name}"?`)) {
    return
  }
  
  try {
    error.value = null
    await storageService.deleteStorage(storageId)
    await fetchData()
  } catch (err: any) {
    error.value = err.message
  }
}

// POST /api/storage/{id}/scan — discover files and queue hashing/metadata extraction
// (listings are side-effect free, so discovery is an explicit action now).
const scanStorage = async (storageId: number) => {
  try {
    scanningId.value = storageId
    error.value = null
    const summary = await storageService.scanStorage(storageId)
    success.value = `Scan complete: ${summary.created} new entr${summary.created === 1 ? 'y' : 'ies'}, ${summary.queued} file${summary.queued === 1 ? '' : 's'} queued for processing`
    setTimeout(() => (success.value = null), 6000)
  } catch (err: any) {
    error.value = err.message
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
            <th>Path</th>
            <th>Description</th>
            <th>Default User</th>
            <th>Default Group</th>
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
              <span class="mono path">{{ storage.path }}</span>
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
              <div class="actions">
                <button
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
    </EditDialog>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
<style scoped>
.path {
  font-size: 0.875rem;
}
</style>
