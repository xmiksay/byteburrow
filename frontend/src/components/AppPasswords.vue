<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { KeyRound, Plus, Trash, Copy, Check, TriangleExclamationPoint } from '@lucide/vue'
import { appPasswordService } from '../services/appPassword'
import { errorMessage } from '../utils/errors'
import type { AppPassword, CreatedAppPassword } from '../types'

const items = ref<AppPassword[]>([])
const loading = ref(false)
const error = ref<string | null>(null)

const newName = ref('')
const creating = ref(false)
const created = ref<CreatedAppPassword | null>(null)
const copied = ref(false)

const fetchItems = async () => {
  try {
    loading.value = true
    error.value = null
    items.value = await appPasswordService.list()
  } catch (err: unknown) {
    error.value = 'Failed to load app passwords: ' + errorMessage(err)
  } finally {
    loading.value = false
  }
}

const createPassword = async () => {
  if (!newName.value.trim()) return
  try {
    creating.value = true
    error.value = null
    created.value = await appPasswordService.create(newName.value)
    copied.value = false
    newName.value = ''
    await fetchItems()
  } catch (err: unknown) {
    error.value = 'Failed to create app password: ' + errorMessage(err)
  } finally {
    creating.value = false
  }
}

const copyToken = async () => {
  if (!created.value) return
  try {
    await navigator.clipboard.writeText(created.value.token)
    copied.value = true
  } catch {
    error.value = 'Copy failed — select the password and copy it manually.'
  }
}

const revoke = async (item: AppPassword) => {
  if (!confirm(`Revoke "${item.name}"? Devices using it will stop syncing immediately.`)) return
  try {
    await appPasswordService.revoke(item.id)
    if (created.value?.id === item.id) created.value = null
    await fetchItems()
  } catch (err: unknown) {
    error.value = 'Failed to revoke: ' + errorMessage(err)
  }
}

const formatDate = (iso: string | null | undefined) =>
  iso ? new Date(iso).toLocaleString() : 'Never'

onMounted(fetchItems)
</script>

<template>
  <div class="management-container fade-in">
    <div class="area-header">
      <div class="header-content">
        <h2>App Passwords</h2>
        <p>
          Give each device (phone, laptop, calendar app) its own password for WebDAV, CalDAV and
          CardDAV. Use it with your username; revoke it when the device is lost.
        </p>
      </div>
    </div>

    <form class="create-form glass-panel" @submit.prevent="createPassword">
      <input
        v-model="newName"
        type="text"
        maxlength="100"
        placeholder="Device name, e.g. Pixel 8 DAVx5"
        aria-label="Device name"
      />
      <button type="submit" class="btn-primary" :disabled="creating || !newName.trim()">
        <Plus :size="18" />
        <span>{{ creating ? 'Creating...' : 'Create' }}</span>
      </button>
    </form>

    <div v-if="created" class="token-panel glass-panel" role="alert">
      <div class="token-warning">
        <TriangleExclamationPoint :size="18" />
        <span>
          Copy the password for <strong>{{ created.name }}</strong> now — it will not be shown again.
        </span>
      </div>
      <div class="token-row">
        <code class="token">{{ created.token }}</code>
        <button class="btn-primary" type="button" @click="copyToken">
          <component :is="copied ? Check : Copy" :size="16" />
          <span>{{ copied ? 'Copied' : 'Copy' }}</span>
        </button>
      </div>
      <button class="btn-secondary done" type="button" @click="created = null">Done</button>
    </div>

    <div v-if="error" class="error-state glass-panel">
      <p>{{ error }}</p>
    </div>

    <div v-if="loading && items.length === 0" class="loading-state">
      <div class="spinner"></div>
      <p>Loading app passwords...</p>
    </div>

    <div v-else-if="items.length === 0" class="empty-state glass-panel">
      <KeyRound :size="48" style="opacity: 0.2" />
      <p>No app passwords yet.</p>
    </div>

    <ul v-else class="list glass-panel">
      <li v-for="item in items" :key="item.id" class="row">
        <KeyRound :size="18" class="row-icon" />
        <div class="row-main">
          <span class="row-name">{{ item.name }}</span>
          <span class="row-meta">
            Created {{ formatDate(item.created_at) }} · Last used {{ formatDate(item.last_used_at) }}
          </span>
        </div>
        <button class="btn-icon-sm danger" :title="`Revoke ${item.name}`" @click="revoke(item)">
          <Trash :size="16" />
        </button>
      </li>
    </ul>
  </div>
</template>

<style scoped>
.management-container {
  display: flex;
  flex-direction: column;
  gap: 24px;
}

.area-header p {
  color: var(--text-secondary);
  max-width: 640px;
}

.create-form {
  display: flex;
  gap: 12px;
  padding: 16px;
}

.create-form input {
  flex: 1;
  min-width: 0;
  padding: 10px 12px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  border-radius: 8px;
  color: var(--text-primary);
  outline: none;
}

.token-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px;
  border-color: var(--accent-color);
}

.token-warning {
  display: flex;
  align-items: center;
  gap: 8px;
  color: #f5b642;
}

.token-row {
  display: flex;
  gap: 12px;
  align-items: center;
  flex-wrap: wrap;
}

.token {
  flex: 1;
  min-width: 0;
  padding: 10px 12px;
  border-radius: 8px;
  background: rgba(0, 0, 0, 0.3);
  font-family: ui-monospace, monospace;
  overflow-wrap: anywhere;
  user-select: all;
}

.done {
  align-self: flex-end;
}

.error-state {
  padding: 12px 16px;
  color: #ff6b6b;
}

.loading-state,
.empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  padding: 60px;
  gap: 16px;
  text-align: center;
}

.list {
  list-style: none;
  margin: 0;
  padding: 0;
}

.row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 14px 16px;
  border-bottom: 1px solid var(--border-color);
}

.row:last-child {
  border-bottom: none;
}

.row-icon {
  color: var(--accent-color);
  flex-shrink: 0;
}

.row-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.row-name {
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
}

.row-meta {
  font-size: 0.8rem;
  color: var(--text-secondary);
}
</style>
