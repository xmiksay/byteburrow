<script setup lang="ts">
import { X, Save } from '@lucide/vue'

defineProps<{ busy: boolean }>()

const name = defineModel<string>({ required: true })
const emit = defineEmits<{ save: []; cancel: [] }>()
</script>

<template>
  <input
    v-model="name"
    class="rename-input"
    @click.stop
    @keyup.enter="emit('save')"
    @keyup.escape="emit('cancel')"
    autofocus
  />
  <button class="rename-btn" @click.stop="emit('save')" :disabled="busy">
    <Save :size="14" />
  </button>
  <button class="rename-btn" @click.stop="emit('cancel')">
    <X :size="14" />
  </button>
</template>

<style scoped>
.rename-input {
  flex: 1;
  background: rgba(0, 0, 0, 0.3);
  border: 1px solid var(--border-color);
  border-radius: 4px;
  padding: 4px 8px;
  color: var(--text-primary);
  font-size: 0.8125rem;
  outline: none;
  min-width: 100px;
}

.rename-input:focus {
  border-color: var(--accent-color);
}

.rename-btn {
  padding: 6px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  color: var(--text-secondary);
  display: flex;
  align-items: center;
  justify-content: center;
}

.rename-btn:hover {
  background: rgba(255, 255, 255, 0.1);
  color: var(--text-primary);
}
</style>
