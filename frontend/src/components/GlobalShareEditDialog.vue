<script setup lang="ts">
import { ref } from 'vue'
import { storageService } from '../services/storage'
import type { Shared } from '../types'
import { currentExpiry } from '../utils/shareExpiry'
import { shareSettingsOf, sharePayload } from '../utils/shareSettings'
import ShareModal from './share/ShareModal.vue'
import ShareSettingsForm from './share/ShareSettingsForm.vue'

const props = defineProps<{
  share: Shared
}>()

const emit = defineEmits(['close', 'updated'])

const submitting = ref(false)
const settings = ref(shareSettingsOf(props.share))
const expiry = currentExpiry(props.share.expires_at)

const handleUpdate = async () => {
  try {
    submitting.value = true
    await storageService.updateShare(props.share.id, sharePayload(settings.value))
    // Applied: a second save must not extend the expiry again.
    settings.value.expiresInDays = null
    emit('updated')
    emit('close')
  } catch (err: any) {
    alert('Failed to update share: ' + err.message)
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <ShareModal title="Edit Share" :subject="share.path" :submitting="submitting" @close="emit('close')">
    <ShareSettingsForm
      v-model="settings"
      editing
      :current-expiry="expiry"
      :submitting="submitting"
      submit-label="Update share"
      busy-label="Updating..."
      @submit="handleUpdate"
    />
  </ShareModal>
</template>
