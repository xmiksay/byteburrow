<script setup lang="ts">
import { X, Trash } from '@lucide/vue'
import type { DirectoryEntry } from '../../types'
import { getBasename } from '../../utils/file'

defineProps<{
  entry: DirectoryEntry
  deleting: boolean
}>()

const emit = defineEmits<{ close: []; confirm: [] }>()
</script>

<template>
  <div class="modal-overlay" @click.self="emit('close')">
    <div class="modal glass-panel">
      <div class="modal-header">
        <h3>Confirm Delete</h3>
        <button class="btn-icon" @click="emit('close')">
          <X :size="20" />
        </button>
      </div>
      <div class="modal-body">
        <p>Are you sure you want to delete <strong>{{ getBasename(entry.path) }}</strong>?</p>
        <p v-if="entry.entry_type === 'Directory'" class="warning-text">
          This will delete all contents inside the folder.
        </p>
        <div class="modal-footer">
          <button type="button" class="btn-secondary" @click="emit('close')">Cancel</button>
          <button type="button" class="btn-danger" @click="emit('confirm')" :disabled="deleting">
            <Trash :size="16" />
            <span>{{ deleting ? 'Deleting...' : 'Delete' }}</span>
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped src="./explorer-modal.css"></style>
