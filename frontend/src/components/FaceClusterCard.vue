<script setup lang="ts">
// One cluster of unknown faces: its sample crops (each removable — "not this
// person") and the control naming the whole cluster as one contact.
import { computed, ref } from 'vue'
import { UserCheck, X } from '@lucide/vue'
import FaceCrop from './FaceCrop.vue'
import type { Contact, FaceCluster } from '../api'

const NEW = '__new__'

const props = defineProps<{
  cluster: FaceCluster
  contacts: Contact[]
  /** Creating contacts is admin-only on the server. */
  canCreate: boolean
  busy: boolean
}>()

const emit = defineEmits<{
  (e: 'name', contactId: string): void
  (e: 'name-new', name: string): void
  (e: 'remove', faceId: string): void
}>()

const choice = ref('')
const newName = ref('')

const ready = computed(() =>
  choice.value === NEW ? newName.value.trim() !== '' : choice.value !== '',
)

const submit = () => {
  if (!ready.value || props.busy) return
  if (choice.value === NEW) emit('name-new', newName.value.trim())
  else emit('name', choice.value)
}

const hidden = computed(() => props.cluster.size - props.cluster.faces.length)
</script>

<template>
  <article class="cluster glass-panel" :class="{ busy }">
    <header class="cluster-head">
      <span class="count">{{ cluster.size }} {{ cluster.size === 1 ? 'face' : 'faces' }}</span>
    </header>

    <ul class="crops">
      <li v-for="face in cluster.faces" :key="face.id" class="crop">
        <FaceCrop :face="face" :size="88" />
        <button
          class="remove"
          :disabled="busy"
          title="Not this person — take the face out of the group"
          aria-label="Remove face from group"
          @click="emit('remove', face.id)"
        >
          <X :size="14" />
        </button>
      </li>
      <li v-if="hidden > 0" class="more" :title="`${hidden} more faces in this group`">+{{ hidden }}</li>
    </ul>

    <form class="name-form" @submit.prevent="submit">
      <select v-model="choice" :disabled="busy" aria-label="Who is this?">
        <option value="" disabled>Who is this?</option>
        <option v-for="contact in contacts" :key="contact.id" :value="contact.id">
          {{ contact.name }}
        </option>
        <option v-if="canCreate" :value="NEW">+ New person…</option>
      </select>
      <input
        v-if="choice === NEW"
        v-model="newName"
        type="text"
        placeholder="Name"
        aria-label="New person's name"
        :disabled="busy"
      />
      <button type="submit" class="btn-primary name-btn" :disabled="busy || !ready">
        <UserCheck :size="16" />
        <span>Name</span>
      </button>
    </form>
  </article>
</template>

<style scoped>
.cluster {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px;
}

.cluster.busy {
  opacity: 0.6;
}

.count {
  font-size: 0.875rem;
  color: var(--text-secondary);
}

.crops {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  list-style: none;
  margin: 0;
  padding: 0;
}

.crop {
  position: relative;
}

.remove {
  position: absolute;
  top: 4px;
  right: 4px;
  display: flex;
  padding: 3px;
  border-radius: 50%;
  background: rgba(0, 0, 0, 0.6);
  color: #fff;
  opacity: 0;
  transition: opacity 0.15s;
}

.crop:hover .remove,
.remove:focus-visible {
  opacity: 1;
}

@media (hover: none) {
  .remove {
    opacity: 1;
  }
}

.remove:disabled {
  cursor: not-allowed;
}

.more {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 88px;
  height: 88px;
  border-radius: 8px;
  border: 1px dashed var(--border-color);
  color: var(--text-secondary);
}

.name-form {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.name-form select,
.name-form input {
  flex: 1 1 140px;
  min-width: 0;
  padding: 8px 10px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  border-radius: 6px;
  color: var(--text-primary);
}

.name-btn {
  display: flex;
  align-items: center;
  gap: 6px;
}

.name-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
</style>
