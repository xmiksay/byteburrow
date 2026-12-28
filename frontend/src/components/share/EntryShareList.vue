<script setup lang="ts">
import { Share2, Copy, Trash, Clock, Lock, Globe, UserPlus } from '@lucide/vue'
import { publicShareUrl } from '../../utils/url'
import type { Shared } from '../../types'

defineProps<{
  shares: Shared[]
  loading: boolean
  editingShareId: number | null
  /** The recipients of a share, as display text. */
  targetNames: (share: Shared) => string
}>()

const emit = defineEmits<{ edit: [share: Shared]; delete: [shareId: number] }>()

const formatDate = (dateStr?: string | null) => {
  if (!dateStr) return 'Never'
  return new Date(dateStr).toLocaleDateString(undefined, {
    month: 'short',
    day: 'numeric',
    year: 'numeric'
  })
}

const copyToClipboard = (text: string) => {
  navigator.clipboard.writeText(text)
  alert('Link copied to clipboard!')
}

const getPublicLink = (token: string) => publicShareUrl(token)
</script>

<!-- The shares of one entry, each editable and revocable. -->
<template>
<div class="existing-shares">
  <h4>Current Shares</h4>
  
  <div v-if="loading" class="shares-loading">
    <div class="spinner-sm"></div>
  </div>
  
  <div v-else-if="shares.length === 0" class="empty-state">
    <p>No active shares for this entry.</p>
  </div>
  
  <div v-else class="shares-list">
    <div v-for="share in shares" :key="share.id" class="share-item glass-panel" :class="{ 'is-editing': editingShareId === share.id }">
      <div class="share-main">
        <div class="share-type-icon">
          <Globe v-if="share.has_public_link" :size="16" />
          <UserPlus v-else :size="16" />
        </div>
        <div class="share-details">
          <span class="share-target">
            {{ share.has_public_link ? 'Public Link' : targetNames(share) }}
          </span>
          <div class="share-meta">
            <span class="meta-item">
              <Clock :size="12" />
              {{ formatDate(share.expires_at) }}
            </span>
            <span class="meta-item">
              <Lock :size="12" />
              {{ share.can_write ? 'Read/Write' : 'Read-only' }}
            </span>
            <span v-if="share.token" class="meta-item public-link-url">
              {{ getPublicLink(share.token) }}
            </span>
          </div>
        </div>
      </div>
      
      <div class="share-actions">
        <button 
          class="btn-icon-sm" 
          @click="emit('edit', share)"
          title="Edit share"
        >
          <Share2 :size="14" />
        </button>
        <a 
          v-if="share.token" 
          :href="getPublicLink(share.token)"
          target="_blank"
          class="btn-icon-sm"
          title="Open link"
          @click.stop
        >
          <Globe :size="14" />
        </a>
        <button 
          v-if="share.token" 
          class="btn-icon-sm" 
          @click="copyToClipboard(getPublicLink(share.token))"
          title="Copy link"
        >
          <Copy :size="14" />
        </button>
        <button 
          class="btn-icon-sm danger" 
          @click="emit('delete', share.id)"
          title="Revoke share"
        >
          <Trash :size="14" />
        </button>
      </div>
    </div>
  </div>
</div>
</template>

<style scoped>
/* Existing Shares */
.existing-shares h4 {
  font-size: 1rem;
  margin-bottom: 12px;
  color: var(--text-primary);
}

.shares-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.share-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 12px;
  background: rgba(255, 255, 255, 0.02);
  transition: all 0.2s;
  border: 1px solid transparent;
}

.share-item.is-editing {
  border-color: var(--accent-color);
  background: rgba(59, 130, 246, 0.05);
}

.share-main {
  display: flex;
  align-items: center;
  gap: 12px;
}

.share-type-icon {
  width: 32px;
  height: 32px;
  border-radius: 8px;
  background: rgba(59, 130, 246, 0.1);
  color: var(--accent-color);
  display: flex;
  align-items: center;
  justify-content: center;
}

.share-details {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.share-target {
  font-size: 0.875rem;
  font-weight: 500;
}

.share-meta {
  display: flex;
  gap: 12px;
  font-size: 0.75rem;
  color: var(--text-secondary);
}

.meta-item {
  display: flex;
  align-items: center;
  gap: 4px;
}

.public-link-url {
  color: var(--text-secondary);
  flex-basis: 100%;
  overflow-wrap: anywhere;
  user-select: all;
}

.share-actions {
  display: flex;
  gap: 8px;
}

.empty-state {
  text-align: center;
  padding: 30px;
  color: var(--text-secondary);
  background: rgba(255, 255, 255, 0.02);
  border-radius: 12px;
  border: 1px dashed var(--border-color);
}

.shares-loading {
  display: flex;
  justify-content: center;
  padding: 20px;
}

.spinner-sm {
  width: 24px;
  height: 24px;
  border: 2px solid rgba(255, 255, 255, 0.1);
  border-top-color: var(--accent-color);
  border-radius: 50%;
  animation: spin 1s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

</style>
