<script setup lang="ts">
import { onMounted } from 'vue'
import { Printer, Plus, Trash } from '@lucide/vue'
import { useFtpDrops, folderLabel } from '../composables/useFtpDrops'
import type { FtpDrop } from '../types'
import OneTimeToken from './OneTimeToken.vue'

const {
  drops,
  storages,
  loading,
  error,
  name,
  storageId,
  folder,
  creating,
  created,
  nameInvalid,
  canCreate,
  load,
  create,
  revoke,
} = useFtpDrops()

const confirmRevoke = (drop: FtpDrop) => {
  if (!confirm(`Revoke "${drop.name}"? The device using it can no longer upload.`)) return
  return revoke(drop)
}

const formatDate = (iso: string | null | undefined) =>
  iso ? new Date(iso).toLocaleString() : 'Never'

onMounted(load)
</script>

<template>
  <div class="management-container fade-in">
    <div class="area-header">
      <div class="header-content">
        <h2>FTP Drops</h2>
        <p>
          Let a scanner or printer upload over FTP into one folder. The drop's name is the FTP
          username; it can only add files there — never read them or reach anything else. Plain
          FTP: use it on your local network only.
        </p>
      </div>
    </div>

    <form class="create-form glass-panel" @submit.prevent="create">
      <label class="field">
        <span>Name (FTP username)</span>
        <input
          v-model="name"
          type="text"
          maxlength="32"
          placeholder="e.g. office-printer"
          autocapitalize="none"
          spellcheck="false"
          :aria-invalid="nameInvalid"
        />
      </label>
      <label class="field">
        <span>Storage</span>
        <select v-model="storageId">
          <option value="" disabled>Choose a storage</option>
          <option v-for="s in storages" :key="s.id" :value="s.id">{{ s.name }}</option>
        </select>
      </label>
      <label class="field">
        <span>Folder</span>
        <input
          v-model="folder"
          type="text"
          placeholder="e.g. scans/office (empty = storage root)"
          spellcheck="false"
        />
      </label>
      <button type="submit" class="btn-primary" :disabled="!canCreate">
        <Plus :size="18" />
        <span>{{ creating ? 'Creating...' : 'Create' }}</span>
      </button>
      <p v-if="nameInvalid" class="hint error">
        1–32 characters of a–z, 0–9, ".", "_", "-", starting with a letter or digit.
      </p>
      <p v-else class="hint">The folder must already exist and you must be able to write to it.</p>
    </form>

    <OneTimeToken
      v-if="created"
      label="FTP password"
      :name="created.name"
      :token="created.password"
      @done="created = null"
    />

    <div v-if="error" class="error-state glass-panel">
      <p>{{ error }}</p>
    </div>

    <div v-if="loading && drops.length === 0" class="loading-state">
      <div class="spinner"></div>
      <p>Loading FTP drops...</p>
    </div>

    <div v-else-if="drops.length === 0" class="empty-state glass-panel">
      <Printer :size="48" style="opacity: 0.2" />
      <p>No FTP drops yet.</p>
    </div>

    <ul v-else class="list glass-panel">
      <li v-for="drop in drops" :key="drop.id" class="row">
        <Printer :size="18" class="row-icon" />
        <div class="row-main">
          <span class="row-name">{{ drop.name }}</span>
          <span class="row-meta">
            {{ drop.storage_name }}{{ folderLabel(drop.folder) }} · Created
            {{ formatDate(drop.created_at) }} · Last used {{ formatDate(drop.last_used_at) }}
          </span>
        </div>
        <button class="btn-icon-sm danger" :title="`Revoke ${drop.name}`" @click="confirmRevoke(drop)">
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
  flex-wrap: wrap;
  align-items: flex-end;
  gap: 12px;
  padding: 16px;
}

.field {
  flex: 1 1 180px;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 0.8rem;
  color: var(--text-secondary);
}

.field input,
.field select {
  padding: 10px 12px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  border-radius: 8px;
  color: var(--text-primary);
  font-size: 0.9rem;
  outline: none;
}

.field input[aria-invalid='true'] {
  border-color: #ff6b6b;
}

.hint {
  flex-basis: 100%;
  margin: 0;
  font-size: 0.8rem;
  color: var(--text-secondary);
}

.hint.error,
.error-state {
  color: #ff6b6b;
}

.error-state {
  padding: 12px 16px;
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
  overflow-wrap: anywhere;
}
</style>
