<script setup lang="ts">
import { X, Save } from '@lucide/vue'

withDefaults(defineProps<{
  title: string
  submitting: boolean
  maxWidth?: string
}>(), { maxWidth: '500px' })

const emit = defineEmits<{ close: []; submit: [] }>()
</script>

<!-- Create/edit form dialog of the management pages; the fields come in the default slot. -->
<template>
  <div class="modal-overlay" @click.self="emit('close')">
    <div class="modal glass-panel" :style="{ maxWidth }">
      <div class="modal-header">
        <h3>{{ title }}</h3>
        <button class="btn-icon" @click="emit('close')">
          <X :size="20" />
        </button>
      </div>

      <form @submit.prevent="emit('submit')" class="modal-body">
        <slot />

        <div class="modal-footer">
          <button type="button" class="btn-secondary" @click="emit('close')" :disabled="submitting">
            Cancel
          </button>
          <button type="submit" class="btn-primary" :disabled="submitting">
            <Save :size="16" />
            <span>{{ submitting ? 'Saving...' : 'Save' }}</span>
          </button>
        </div>
      </form>
    </div>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
