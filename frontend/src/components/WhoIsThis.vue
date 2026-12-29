<script setup lang="ts">
// "Who is this?" (ADR 0020): groups of unknown faces the server clustered,
// named at once or thinned out face by face.
import { computed, onMounted, ref } from 'vue'
import { UserRoundSearch, RefreshCw, ChevronLeft, ChevronRight } from '@lucide/vue'
import { faceService } from '../services/face'
import { useAuth } from '../composables/useAuth'
import { ContactKeptError, useFaceClusters } from '../composables/useFaceClusters'
import { errorMessage } from '../utils/errors'
import FaceClusterCard from './FaceClusterCard.vue'
import type { Contact, FaceCluster } from '../api'

const { user } = useAuth()
const isAdmin = computed(() => user.value?.admin === true)

const { clusters, page, totalPages, total, loading, error, busyId, load, name, nameAsNew, removeFace } =
  useFaceClusters()

const contacts = ref<Contact[]>([])
const notice = ref<string | null>(null)
const refreshing = ref(false)

const fetchContacts = async () => {
  try {
    contacts.value = await faceService.getContacts()
  } catch (err: unknown) {
    error.value = 'Failed to load contacts: ' + errorMessage(err)
  }
}

const contactName = (id: string) => contacts.value.find((c) => c.id === id)?.name ?? 'the contact'

const onName = async (cluster: FaceCluster, contactId: string) => {
  try {
    const named = await name(cluster, contactId)
    notice.value = `${named} ${named === 1 ? 'face' : 'faces'} named ${contactName(contactId)}.`
  } catch (err: unknown) {
    alert('Failed to name the group: ' + errorMessage(err))
  }
}

const onNameNew = async (cluster: FaceCluster, newName: string) => {
  try {
    const contact = await nameAsNew(cluster, newName)
    notice.value = `Faces named ${contact.name}.`
  } catch (err: unknown) {
    alert(err instanceof ContactKeptError ? err.message : 'Failed to name the group: ' + errorMessage(err))
  } finally {
    // The contact may exist even when naming failed after creating it.
    await fetchContacts()
  }
}

const onRemove = async (cluster: FaceCluster, faceId: string) => {
  try {
    await removeFace(cluster, faceId)
  } catch (err: unknown) {
    alert('Failed to remove the face: ' + errorMessage(err))
  }
}

const refreshClusters = async () => {
  try {
    refreshing.value = true
    notice.value = (await faceService.refreshClusters()).message + ' — reload in a moment.'
  } catch (err: unknown) {
    alert('Re-clustering failed: ' + errorMessage(err))
  } finally {
    refreshing.value = false
  }
}

const goPage = (delta: number) => {
  const next = page.value + delta
  if (next >= 1 && next <= totalPages.value) load(next)
}

onMounted(() => Promise.all([fetchContacts(), load(1)]))
</script>

<template>
  <div class="who fade-in">
    <div class="area-header">
      <div class="header-content">
        <h2><UserRoundSearch :size="24" class="title-icon" /> Who is this?</h2>
        <p>Groups of faces no one has named yet. Name a group, or take out a face that does not belong.</p>
      </div>
      <div class="header-actions">
        <button class="btn-secondary" :disabled="loading" title="Reload the groups" @click="load()">
          Reload
        </button>
        <button
          v-if="isAdmin"
          class="btn-primary icon-btn"
          :disabled="refreshing"
          title="Regroup the unknown faces (runs in the background)"
          @click="refreshClusters"
        >
          <RefreshCw :size="18" :class="{ spinning: refreshing }" />
          <span>Regroup</span>
        </button>
      </div>
    </div>

    <p v-if="notice" class="notice glass-panel">{{ notice }}</p>

    <div v-if="loading && clusters.length === 0" class="state">
      <div class="spinner"></div>
      <p>Loading faces…</p>
    </div>

    <div v-else-if="error" class="state error glass-panel">
      <p>{{ error }}</p>
      <button class="btn-primary" @click="load()">Retry</button>
    </div>

    <div v-else-if="clusters.length === 0" class="state glass-panel">
      <UserRoundSearch :size="48" style="opacity: 0.3" />
      <p>No unnamed groups of faces right now.</p>
    </div>

    <template v-else>
      <div class="grid">
        <FaceClusterCard
          v-for="cluster in clusters"
          :key="cluster.id"
          :cluster="cluster"
          :contacts="contacts"
          :can-create="isAdmin"
          :busy="busyId === cluster.id"
          @name="onName(cluster, $event)"
          @name-new="onNameNew(cluster, $event)"
          @remove="onRemove(cluster, $event)"
        />
      </div>

      <div v-if="totalPages > 1" class="pagination">
        <button class="btn-secondary" :disabled="page <= 1" @click="goPage(-1)">
          <ChevronLeft :size="16" />
          <span>Prev</span>
        </button>
        <span class="mono">page {{ page }} of {{ totalPages }} · {{ total }} groups</span>
        <button class="btn-secondary" :disabled="page >= totalPages" @click="goPage(1)">
          <span>Next</span>
          <ChevronRight :size="16" />
        </button>
      </div>
    </template>
  </div>
</template>

<style scoped>
.who {
  display: flex;
  flex-direction: column;
  gap: 24px;
}

.area-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 16px;
}

.area-header h2 {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 1.75rem;
  margin-bottom: 4px;
}

.area-header p {
  color: var(--text-secondary);
}

.title-icon {
  color: var(--accent-color);
}

.header-actions {
  display: flex;
  gap: 8px;
}

.icon-btn {
  display: flex;
  align-items: center;
  gap: 8px;
}

.icon-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.spinning {
  animation: spin 1s linear infinite;
}

.notice {
  padding: 12px 16px;
  font-size: 0.875rem;
  color: var(--success-color);
  background: rgba(16, 185, 129, 0.08);
  border: 1px solid rgba(16, 185, 129, 0.2);
}

.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 320px), 1fr));
  gap: 16px;
}

.state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 64px 16px;
  text-align: center;
  gap: 16px;
}

.state.error {
  color: var(--danger-color);
}

.pagination {
  display: flex;
  justify-content: center;
  align-items: center;
  gap: 16px;
}

.pagination button {
  display: flex;
  align-items: center;
  gap: 4px;
}

.mono {
  font-family: monospace;
  font-size: 0.8125rem;
  color: var(--text-secondary);
}

.spinner {
  width: 40px;
  height: 40px;
  border: 3px solid rgba(255, 255, 255, 0.1);
  border-top-color: var(--accent-color);
  border-radius: 50%;
  animation: spin 1s linear infinite;
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
