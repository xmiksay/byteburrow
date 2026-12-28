<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { Users, SquarePen, Trash, X, UserPlus, Key } from '@lucide/vue'
import { userService } from '../services/user'
import { useEditDialog } from '../composables/useEditDialog'
import type { User as UserResponse, UpdateUserRequest } from '../types'
import ChangePasswordDialog from './ChangePasswordDialog.vue'
import EditDialog from './EditDialog.vue'

const users = ref<UserResponse[]>([])
const loading = ref(true)
const error = ref<string | null>(null)

// Password Dialog state
const showPasswordDialog = ref(false)
const passwordDialogUser = ref<{id: number, name: string} | null>(null)

const dialog = useEditDialog(() => ({
  name: '',
  description: '',
  username: '',
  password: '',
  enabled: true,
  admin: false,
}))
const { form: formData, errors: formErrors, submitting } = dialog

const fetchUsers = async () => {
  try {
    loading.value = true
    error.value = null
    users.value = await userService.getUsers()
  } catch (err: any) {
    error.value = err.message
  } finally {
    loading.value = false
  }
}

const openEditModal = (user: UserResponse) =>
  dialog.openEdit(user.id, {
    name: user.name,
    description: user.description || '',
    username: user.username,
    password: '', // Don't populate password for security
    enabled: user.enabled,
    admin: user.admin,
  })

const handleSubmit = async () => {
  const f = formData.value
  const creating = dialog.editingId.value === null
  const valid = dialog.validate([
    ['name', !!f.name.trim(), 'Name is required'],
    ['username', !!f.username.trim(), 'Username is required'],
    ['password', !creating || !!f.password, 'Password is required'],
  ])
  if (!valid) return

  try {
    submitting.value = true
    error.value = null

    const payload: UpdateUserRequest = {
      name: f.name,
      username: f.username,
      enabled: f.enabled,
      admin: f.admin,
    }
    if (f.description) {
      payload.description = f.description
    }
    if (f.password) {
      payload.password = f.password
    }
    if (dialog.editingId.value === null) {
      await userService.createUser({ ...payload, name: f.name, username: f.username, password: f.password })
    } else {
      await userService.updateUser(dialog.editingId.value, payload)
    }

    await fetchUsers()
    dialog.close()
  } catch (err: any) {
    error.value = err.message
  } finally {
    submitting.value = false
  }
}

const deleteUser = async (userId: number, username: string) => {
  if (!confirm(`Are you sure you want to delete user "${username}"?`)) {
    return
  }

  try {
    error.value = null
    await userService.deleteUser(userId)
    await fetchUsers()
  } catch (err: any) {
    error.value = err.message
  }
}

const openPasswordDialog = (user: UserResponse) => {
  passwordDialogUser.value = { id: user.id, name: user.name }
  showPasswordDialog.value = true
}

onMounted(() => {
  fetchUsers()
})
</script>

<template>
  <div class="management">
    <div class="area-header">
      <div>
        <h2>User Management</h2>
        <p>Manage user accounts and permissions.</p>
      </div>
      <button class="btn-primary" @click="dialog.openCreate()">
        <UserPlus :size="18" />
        <span>Create User</span>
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
      <p>Loading users...</p>
    </div>

    <div v-else class="management-table glass-panel">
      <table>
        <thead>
          <tr>
            <th>Name</th>
            <th>Username</th>
            <th>Description</th>
            <th>Status</th>
            <th>Role</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="user in users" :key="user.id">
            <td>
              <div class="name-cell">
                <Users :size="16" />
                <span>{{ user.name }}</span>
              </div>
            </td>
            <td>
              <span class="mono">{{ user.username }}</span>
            </td>
            <td>
              <span class="description">{{ user.description || '-' }}</span>
            </td>
            <td>
              <span :class="['badge', user.enabled ? 'success' : 'muted']">
                {{ user.enabled ? 'Active' : 'Disabled' }}
              </span>
            </td>
            <td>
              <span :class="['badge', { admin: user.admin }]">
                {{ user.admin ? 'Admin' : 'User' }}
              </span>
            </td>
            <td>
              <div class="actions">
                <button class="btn-icon" @click="openEditModal(user)" title="Edit user">
                  <SquarePen :size="16" />
                </button>
                <button class="btn-icon" @click="openPasswordDialog(user)" title="Change Password">
                  <Key :size="16" />
                </button>
                <button class="btn-icon danger" @click="deleteUser(user.id, user.username)" title="Delete user">
                  <Trash :size="16" />
                </button>
              </div>
            </td>
          </tr>
        </tbody>
      </table>

      <div v-if="users.length === 0" class="empty-state">
        <Users :size="48" style="opacity: 0.3" />
        <p>No users found.</p>
      </div>
    </div>

    <EditDialog
      v-if="dialog.open.value"
      :title="dialog.editingId.value === null ? 'Create User' : 'Edit User'"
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
          placeholder="Full name"
          :class="{ error: formErrors.name }"
        />
        <span v-if="formErrors.name" class="error-message">{{ formErrors.name }}</span>
      </div>

      <div class="form-group">
        <label for="username">Username *</label>
        <input
          id="username"
          v-model="formData.username"
          type="text"
          placeholder="username"
          :class="{ error: formErrors.username }"
        />
        <span v-if="formErrors.username" class="error-message">{{ formErrors.username }}</span>
      </div>

      <div class="form-group">
        <label for="password">
          Password {{ dialog.editingId.value !== null ? '(leave empty to keep current)' : '*' }}
        </label>
        <input
          id="password"
          v-model="formData.password"
          type="password"
          placeholder="••••••••"
          :class="{ error: formErrors.password }"
        />
        <span v-if="formErrors.password" class="error-message">{{ formErrors.password }}</span>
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
        <div class="form-group checkbox">
          <label>
            <input type="checkbox" v-model="formData.enabled" />
            <span>Account enabled</span>
          </label>
        </div>

        <div class="form-group checkbox">
          <label>
            <input type="checkbox" v-model="formData.admin" />
            <span>Administrator</span>
          </label>
        </div>
      </div>
    </EditDialog>

    <ChangePasswordDialog 
      v-if="showPasswordDialog && passwordDialogUser"
      :user-id="passwordDialogUser.id"
      :user-name="passwordDialogUser.name"
      @close="showPasswordDialog = false"
      @success="showPasswordDialog = false"
    />
  </div>
</template>

<style scoped src="../styles/management.css"></style>
