<script setup lang="ts">
import { ref, watch } from 'vue'
import { Copy, Check, TriangleExclamationPoint } from '@lucide/vue'

const props = defineProps<{
  /** What the secret is called in the warning ("password", "token"). */
  label: string
  /** Whose secret it is (device or worker name). */
  name: string
  token: string
}>()

const emit = defineEmits<{ done: [] }>()

const copied = ref(false)
const copyError = ref(false)

watch(() => props.token, () => {
  copied.value = false
  copyError.value = false
})

const copy = async () => {
  try {
    await navigator.clipboard.writeText(props.token)
    copied.value = true
    copyError.value = false
  } catch {
    copyError.value = true
  }
}
</script>

<!-- A freshly created secret (app password, worker token): the only time the server returns it. -->
<template>
  <div class="token-panel glass-panel" role="alert">
    <div class="token-warning">
      <TriangleExclamationPoint :size="18" />
      <span>
        Copy the {{ label }} for <strong>{{ name }}</strong> now — it will not be shown again.
      </span>
    </div>
    <div class="token-row">
      <code class="token">{{ token }}</code>
      <button class="btn-primary" type="button" @click="copy">
        <component :is="copied ? Check : Copy" :size="16" />
        <span>{{ copied ? 'Copied' : 'Copy' }}</span>
      </button>
    </div>
    <p v-if="copyError" class="copy-error">Copy failed — select the {{ label }} and copy it manually.</p>
    <button class="btn-secondary done" type="button" @click="emit('done')">Done</button>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
<style scoped>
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

.copy-error {
  color: #ff6b6b;
  font-size: 0.875rem;
}

.done {
  align-self: flex-end;
}
</style>
