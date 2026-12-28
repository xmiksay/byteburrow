<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { Cpu, Trash, X, Plus, RefreshCw } from '@lucide/vue'
import { workerService } from '../services/worker'
import { useEditDialog } from '../composables/useEditDialog'
import { errorMessage } from '../utils/errors'
import { lastSeenLabel, workerState } from '../utils/worker'
import type { CreatedWorker, Worker } from '../types'
import EditDialog from './EditDialog.vue'
import OneTimeToken from './OneTimeToken.vue'

const STATE_BADGE = {
  connected: { label: 'Connected', class: 'success' },
  offline: { label: 'Offline', class: 'muted' },
  never: { label: 'Never connected', class: 'muted' },
} as const

const workers = ref<Worker[]>([])
const loading = ref(true)
const error = ref<string | null>(null)
const created = ref<CreatedWorker | null>(null)

const dialog = useEditDialog(() => ({ name: '' }))
const { form: formData, errors: formErrors, submitting } = dialog

const fetchWorkers = async () => {
  try {
    loading.value = true
    error.value = null
    workers.value = await workerService.list()
  } catch (err: unknown) {
    error.value = 'Failed to load workers: ' + errorMessage(err)
  } finally {
    loading.value = false
  }
}

const handleSubmit = async () => {
  const name = formData.value.name.trim()
  if (!dialog.validate([['name', !!name, 'Name is required']])) return

  try {
    submitting.value = true
    error.value = null
    created.value = await workerService.create(name)
    dialog.close()
    await fetchWorkers()
  } catch (err: unknown) {
    formErrors.value = { name: errorMessage(err) }
  } finally {
    submitting.value = false
  }
}

const revoke = async (worker: Worker) => {
  const live = worker.connected ? ' It is connected now and will be disconnected;' : ''
  if (!confirm(`Revoke worker "${worker.name}"?${live} its token stops working immediately.`)) return

  try {
    error.value = null
    await workerService.revoke(worker.id)
    if (created.value?.id === worker.id) created.value = null
    await fetchWorkers()
  } catch (err: unknown) {
    error.value = 'Failed to revoke: ' + errorMessage(err)
  }
}

const formatDate = (iso: string) => new Date(iso).toLocaleString()

onMounted(fetchWorkers)
</script>

<template>
  <div class="management">
    <div class="area-header">
      <div>
        <h2>Workers</h2>
        <p>
          Processing workers take metadata extraction (and later thumbnails and faces) off this
          server. Create a token here and set it as <code>BYTEBURROW_WORKER__TOKEN</code> on the
          worker host.
        </p>
      </div>
      <div class="header-actions">
        <button class="btn-icon" title="Refresh" :disabled="loading" @click="fetchWorkers">
          <RefreshCw :size="16" :class="{ spinning: loading }" />
        </button>
        <button class="btn-primary" @click="dialog.openCreate()">
          <Plus :size="18" />
          <span>Create Worker</span>
        </button>
      </div>
    </div>

    <OneTimeToken
      v-if="created"
      label="token"
      :name="created.name"
      :token="created.token"
      @done="created = null"
    />

    <div v-if="error" class="error-banner glass-panel">
      <p>{{ error }}</p>
      <button @click="error = null" class="btn-icon">
        <X :size="16" />
      </button>
    </div>

    <div v-if="loading && workers.length === 0" class="loading-state">
      <div class="spinner"></div>
      <p>Loading workers...</p>
    </div>

    <div v-else class="management-table glass-panel">
      <table v-if="workers.length > 0">
        <thead>
          <tr>
            <th>Name</th>
            <th>Status</th>
            <th>Last seen</th>
            <th>Created</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="worker in workers" :key="worker.id">
            <td>
              <div class="name-cell">
                <Cpu :size="16" />
                <span>{{ worker.name }}</span>
              </div>
            </td>
            <td>
              <span class="badge" :class="STATE_BADGE[workerState(worker)].class">
                {{ STATE_BADGE[workerState(worker)].label }}
              </span>
            </td>
            <td>
              <span
                class="description"
                :title="worker.last_seen_at ? formatDate(worker.last_seen_at) : undefined"
              >
                {{ worker.connected ? 'Now' : lastSeenLabel(worker.last_seen_at) }}
              </span>
            </td>
            <td>
              <span class="description">{{ formatDate(worker.created_at) }}</span>
            </td>
            <td>
              <div class="actions">
                <button class="btn-icon danger" :title="`Revoke ${worker.name}`" @click="revoke(worker)">
                  <Trash :size="16" />
                </button>
              </div>
            </td>
          </tr>
        </tbody>
      </table>

      <div v-if="workers.length === 0" class="empty-state">
        <Cpu :size="48" style="opacity: 0.3" />
        <p>No workers yet. Without one, this server extracts metadata itself.</p>
      </div>
    </div>

    <EditDialog
      v-if="dialog.open.value"
      title="Create Worker"
      :submitting="submitting"
      @close="dialog.close"
      @submit="handleSubmit"
    >
      <div class="form-group">
        <label for="worker-name">Name *</label>
        <input
          id="worker-name"
          v-model="formData.name"
          type="text"
          maxlength="100"
          placeholder="Worker host, e.g. gpu-box"
          :class="{ error: formErrors.name }"
        />
        <span v-if="formErrors.name" class="error-message">{{ formErrors.name }}</span>
      </div>
    </EditDialog>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
<style scoped>
.area-header p {
  max-width: 640px;
}

.header-actions {
  display: flex;
  gap: 8px;
  align-items: center;
}
</style>
