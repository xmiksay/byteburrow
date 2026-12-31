<script setup lang="ts">
import { Share2, Globe, UserPlus, Users as GroupsIcon } from '@lucide/vue'
import { isInvalidExpiry, MAX_EXPIRES_IN_DAYS } from '../../utils/shareExpiry'
import { canSubmitShare, type ShareSettings } from '../../utils/shareSettings'
import UserSelect from '../UserSelect.vue'
import GroupSelect from '../GroupSelect.vue'

defineProps<{
  /** Editing an existing share: an empty expiry keeps the current one. */
  editing: boolean
  currentExpiry: { text: string; expired: boolean } | null
  submitting: boolean
  submitLabel: string
  busyLabel: string
}>()

const settings = defineModel<ShareSettings>({ required: true })
const emit = defineEmits<{ submit: [] }>()
</script>

<template>
  <div class="share-options glass-panel">
    <div class="setting-row">
      <div class="setting-info">
        <label><Globe :size="16" style="display: inline; vertical-align: middle; margin-right: 4px;" /> Public Link</label>
        <span>Anyone with the link can access</span>
      </div>
      <label class="toggle">
        <input type="checkbox" v-model="settings.publicLink" />
        <span class="slider"></span>
      </label>
    </div>

    <div class="selection-section">
      <label class="section-label"><UserPlus :size="16" /> Shared Users</label>
      <UserSelect v-model="settings.userIds" multiple />
    </div>

    <div class="selection-section">
      <label class="section-label"><GroupsIcon :size="16" /> Shared Groups</label>
      <GroupSelect v-model="settings.groupIds" multiple />
    </div>

    <div class="divider"></div>

    <div class="setting-row">
      <div class="setting-info">
        <label>Allow Write Access</label>
        <span>Recipients can edit or upload files</span>
      </div>
      <label class="toggle">
        <input type="checkbox" v-model="settings.canWrite" />
        <span class="slider"></span>
      </label>
    </div>

    <div class="setting-row">
      <div class="setting-info">
        <label>Expiration (days)</label>
        <span>{{ editing ? 'Empty keeps the current expiry; 0 for never' : 'Empty or 0 for never' }}</span>
        <span v-if="currentExpiry" :class="{ 'expiry-expired': currentExpiry.expired }">
          Current: {{ currentExpiry.text }}{{ currentExpiry.expired ? ' (expired)' : '' }}
        </span>
        <span v-if="isInvalidExpiry(settings.expiresInDays)" class="expiry-expired">
          Enter 0 or a positive number of days (at most {{ MAX_EXPIRES_IN_DAYS }})
        </span>
      </div>
      <input
        type="number"
        v-model="settings.expiresInDays"
        class="number-input"
        min="0"
        :placeholder="editing ? 'keep' : ''"
      />
    </div>

    <button
      class="btn-primary share-btn"
      @click="emit('submit')"
      :disabled="submitting || !canSubmitShare(settings)"
    >
      <Share2 :size="18" />
      <span>{{ submitting ? busyLabel : submitLabel }}</span>
    </button>

    <slot />
  </div>
</template>

<style scoped>
.expiry-expired { color: var(--danger-color) !important; }

.share-options {
  padding: 24px;
  display: flex;
  flex-direction: column;
  gap: 20px;
}

.selection-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.section-label {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 0.875rem;
  font-weight: 500;
  color: var(--text-primary);
}

.divider {
  height: 1px;
  background: var(--border-color);
  margin: 4px 0;
}


.setting-row {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 20px;
}

.setting-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.setting-info label {
  font-size: 0.875rem;
  font-weight: 500;
}

.setting-info span {
  font-size: 0.75rem;
  color: var(--text-secondary);
}

.number-input {
  width: 70px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
  color: white;
  padding: 6px 10px;
  border-radius: 6px;
  outline: none;
}

.share-btn {
  margin-top: 8px;
  width: 100%;
}

/* Toggle Switch */
.toggle {
  position: relative;
  display: inline-block;
  width: 44px;
  height: 22px;
}

.toggle input {
  opacity: 0;
  width: 0;
  height: 0;
}

.slider {
  position: absolute;
  cursor: pointer;
  top: 0;
  left: 0;
  right: 0;
  bottom: 0;
  background-color: rgba(255, 255, 255, 0.1);
  transition: .2s;
  border-radius: 34px;
}

.slider:before {
  position: absolute;
  content: "";
  height: 16px;
  width: 16px;
  left: 3px;
  bottom: 3px;
  background-color: white;
  transition: .2s;
  border-radius: 50%;
}

input:checked + .slider {
  background-color: var(--accent-color);
}

input:checked + .slider:before {
  transform: translateX(22px);
}

</style>
