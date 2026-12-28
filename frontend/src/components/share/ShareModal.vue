<script setup lang="ts">
import { X, Share2 } from '@lucide/vue'

defineProps<{
  title: string
  /** What is shared, shown under the title. */
  subject: string
  submitting: boolean
}>()

const emit = defineEmits<{ close: [] }>()
</script>

<!-- Modal shell of the share dialogs; the body comes in the default slot. -->
<template>
  <div class="modal-overlay" @click.self="emit('close')">
    <div class="modal glass-panel fade-in">
      <div class="modal-header">
        <div class="header-title">
          <Share2 :size="20" class="header-icon" />
          <h3>{{ title }}</h3>
        </div>
        <button class="btn-icon" @click="emit('close')" :disabled="submitting">
          <X :size="20" />
        </button>
      </div>

      <div class="modal-body">
        <p class="modal-subtitle">Sharing: <strong>{{ subject }}</strong></p>
        <slot />
      </div>
    </div>
  </div>
</template>

<style scoped>
.modal-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.7);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 5000;
  padding: 20px;
  backdrop-filter: blur(8px);
}

.modal {
  width: 100%;
  max-width: 500px;
  box-shadow: 0 20px 25px -5px rgba(0, 0, 0, 0.3);
}

.modal-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 20px 24px;
  border-bottom: 1px solid var(--border-color);
}

.header-title {
  display: flex;
  align-items: center;
  gap: 12px;
}

.header-icon {
  color: var(--accent-color);
}

.modal-body {
  padding: 24px;
  max-height: 80vh;
  overflow-y: auto;
  scrollbar-width: thin;
}

.modal-subtitle {
  font-size: 0.875rem;
  color: var(--text-secondary);
  margin-bottom: 20px;
}

.btn-icon {
  background: none;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  padding: 4px;
  transition: color 0.2s;
}

.btn-icon:hover {
  color: var(--text-primary);
}

.fade-in {
  animation: fadeIn 0.2s ease-out;
}

@keyframes fadeIn {
  from { opacity: 0; transform: scale(0.95); }
  to { opacity: 1; transform: scale(1); }
}
</style>
