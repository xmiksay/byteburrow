<script setup lang="ts">
import type { S3Form } from '../utils/storageForm'

defineProps<{
  errors: Record<string, string>
  /** Editing an existing storage: an empty secret keeps the stored one. */
  editing: boolean
}>()

const s3 = defineModel<S3Form>({ required: true })
</script>

<!-- The S3 connection settings of the storage form (MinIO/Garage, path-style; ADR 0021). -->
<template>
  <div class="form-group">
    <label for="s3-endpoint">Endpoint *</label>
    <input
      id="s3-endpoint"
      v-model="s3.endpoint"
      type="url"
      placeholder="http://garage.lan:3900"
      spellcheck="false"
      :class="{ error: errors['s3.endpoint'] }"
    />
    <span v-if="errors['s3.endpoint']" class="error-message">{{ errors['s3.endpoint'] }}</span>
  </div>

  <div class="form-row">
    <div class="form-group">
      <label for="s3-bucket">Bucket *</label>
      <input
        id="s3-bucket"
        v-model="s3.bucket"
        type="text"
        placeholder="byteburrow"
        spellcheck="false"
        :class="{ error: errors['s3.bucket'] }"
      />
      <span v-if="errors['s3.bucket']" class="error-message">{{ errors['s3.bucket'] }}</span>
    </div>
    <div class="form-group">
      <label for="s3-prefix">Prefix</label>
      <input
        id="s3-prefix"
        v-model="s3.prefix"
        type="text"
        placeholder="empty = whole bucket"
        spellcheck="false"
      />
    </div>
  </div>

  <div class="form-group">
    <label for="s3-region">Region</label>
    <input id="s3-region" v-model="s3.region" type="text" placeholder="garage" spellcheck="false" />
  </div>

  <div class="form-row">
    <div class="form-group">
      <label for="s3-key-id">Access key ID *</label>
      <input
        id="s3-key-id"
        v-model="s3.access_key_id"
        type="text"
        autocomplete="off"
        spellcheck="false"
        :class="{ error: errors['s3.access_key_id'] }"
      />
      <span v-if="errors['s3.access_key_id']" class="error-message">
        {{ errors['s3.access_key_id'] }}
      </span>
    </div>
    <div class="form-group">
      <label for="s3-secret">Secret access key{{ editing ? '' : ' *' }}</label>
      <input
        id="s3-secret"
        v-model="s3.secret_access_key"
        type="password"
        autocomplete="new-password"
        :placeholder="editing ? 'Leave empty to keep' : ''"
        :class="{ error: errors['s3.secret_access_key'] }"
      />
      <span v-if="errors['s3.secret_access_key']" class="error-message">
        {{ errors['s3.secret_access_key'] }}
      </span>
    </div>
  </div>
</template>

<style scoped src="../styles/management.css"></style>
