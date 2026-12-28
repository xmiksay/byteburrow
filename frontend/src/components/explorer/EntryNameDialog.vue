<script setup lang="ts">
import { ref } from 'vue'
import { X, Save } from '@lucide/vue'

const props = withDefaults(defineProps<{
  title: string
  placeholder: string
  initialName?: string
  submitting: boolean
  submitLabel?: string
  submittingLabel?: string
  /** Emit the name trimmed (the explorer sends it as typed). */
  trim?: boolean
}>(), { initialName: '', submitLabel: 'Confirm', submittingLabel: 'Processing...', trim: true })

const emit = defineEmits<{ close: []; submit: [name: string] }>()

const name = ref(props.initialName)

const submit = () => {
  if (name.value.trim()) emit('submit', props.trim ? name.value.trim() : name.value)
}
</script>

<template>
  <div class="modal-overlay" @click.self="emit('close')">
    <div class="modal glass-panel">
      <div class="modal-header">
        <h3>{{ title }}</h3>
        <button class="btn-icon" @click="emit('close')">
          <X :size="20" />
        </button>
      </div>

      <form @submit.prevent="submit" class="modal-body">
        <div class="form-group">
          <label for="itemName">Name</label>
          <input id="itemName" v-model="name" type="text" :placeholder="placeholder" autofocus />
        </div>

        <div class="modal-footer">
          <button type="button" class="btn-secondary" @click="emit('close')" :disabled="submitting">
            Cancel
          </button>
          <button type="submit" class="btn-primary" :disabled="submitting || !name.trim()">
            <Save :size="16" />
            <span>{{ submitting ? submittingLabel : submitLabel }}</span>
          </button>
        </div>
      </form>
    </div>
  </div>
</template>

<style scoped src="./explorer-modal.css"></style>
