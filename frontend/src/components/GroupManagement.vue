<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { Users, SquarePen, Trash, X, Plus } from '@lucide/vue'
import { groupService } from '../services/group'
import { useEditDialog } from '../composables/useEditDialog'
import type { Group, CreateGroupRequest } from '../types'
import EditDialog from './EditDialog.vue'

const groups = ref<Group[]>([])
const loading = ref(true)
const error = ref<string | null>(null)

const dialog = useEditDialog(() => ({ name: '', description: '' }))
const { form: formData, errors: formErrors, submitting } = dialog

const fetchGroups = async () => {
  try {
    loading.value = true
    error.value = null
    groups.value = await groupService.getGroups()
  } catch (err: any) {
    error.value = err.message
  } finally {
    loading.value = false
  }
}

const openEditModal = (group: Group) =>
  dialog.openEdit(group.id, { name: group.name, description: group.description || '' })

const handleSubmit = async () => {
  if (!dialog.validate([['name', !!formData.value.name.trim(), 'Name is required']])) return

  try {
    submitting.value = true
    error.value = null

    // Create and update take the same body.
    const payload: CreateGroupRequest = { name: formData.value.name }
    if (formData.value.description) {
      payload.description = formData.value.description
    }
    if (dialog.editingId.value === null) {
      await groupService.createGroup(payload)
    } else {
      await groupService.updateGroup(dialog.editingId.value, payload)
    }

    await fetchGroups()
    dialog.close()
  } catch (err: any) {
    error.value = err.message
  } finally {
    submitting.value = false
  }
}

const deleteGroup = async (groupId: string, name: string) => {
  if (!confirm(`Are you sure you want to delete group "${name}"?`)) {
    return
  }

  try {
    error.value = null
    await groupService.deleteGroup(groupId)
    await fetchGroups()
  } catch (err: any) {
    error.value = err.message
  }
}

onMounted(() => {
  fetchGroups()
})
</script>

<template>
  <div class="management">
    <div class="area-header">
      <div>
        <h2>Group Management</h2>
        <p>Manage user groups and permissions.</p>
      </div>
      <button class="btn-primary" @click="dialog.openCreate()">
        <Plus :size="18" />
        <span>Create Group</span>
      </button>
    </div>

    <div v-if="error" class="error-banner glass-panel">
      <p>{{ error }}</p>
      <button @click="error = null" class="btn-icon">
        <X :size="16" />
      </button>
    </div>

    <div v-if="loading" class="loading-state">
      <div class="spinner"></div>
      <p>Loading groups...</p>
    </div>

    <div v-else class="management-table glass-panel">
      <table v-if="groups.length > 0">
        <thead>
          <tr>
            <th>ID</th>
            <th>Name</th>
            <th>Description</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="group in groups" :key="group.id">
            <td>
              <span class="badge id-badge">{{ group.id }}</span>
            </td>
            <td>
              <div class="name-cell">
                <Users :size="16" />
                <span>{{ group.name }}</span>
              </div>
            </td>
            <td>
              <span class="description">{{ group.description || '-' }}</span>
            </td>
            <td>
              <div class="actions">
                <button class="btn-icon" @click="openEditModal(group)" title="Edit group">
                  <SquarePen :size="16" />
                </button>
                <button class="btn-icon danger" @click="deleteGroup(group.id, group.name)" title="Delete group">
                  <Trash :size="16" />
                </button>
              </div>
            </td>
          </tr>
        </tbody>
      </table>

      <div v-if="groups.length === 0" class="empty-state">
        <Users :size="48" style="opacity: 0.3" />
        <p>No groups found.</p>
      </div>
    </div>

    <EditDialog
      v-if="dialog.open.value"
      :title="dialog.editingId.value === null ? 'Create Group' : 'Edit Group'"
      :submitting="submitting"
      @close="dialog.close"
      @submit="handleSubmit"
    >
      <div class="form-group">
        <label for="name">Name *</label>
        <input
          id="name"
          v-model="formData.name"
          type="text"
          placeholder="Group name"
          :class="{ error: formErrors.name }"
        />
        <span v-if="formErrors.name" class="error-message">{{ formErrors.name }}</span>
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
    </EditDialog>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
<style scoped>
.id-badge {
  font-family: monospace;
}
</style>
