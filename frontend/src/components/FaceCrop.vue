<script setup lang="ts">
// One face, cropped out of its image's stored thumbnail by CSS (faceCrop.ts).
// The image icon shows until the thumbnail exists or when it fails to load.
import { computed, ref, watch } from 'vue'
import { ScanFace } from '@lucide/vue'
import { cropStyle } from '../utils/faceCrop'
import { thumbnailUrl } from '../utils/url'
import type { FaceRef } from '../api'

const props = withDefaults(defineProps<{ face: FaceRef; size?: number }>(), { size: 96 })

const natural = ref<{ w: number; h: number } | null>(null)
const failed = ref(false)

watch(
  () => props.face.hash,
  () => {
    natural.value = null
    failed.value = false
  },
)

const style = computed(() =>
  natural.value ? cropStyle(props.face.bbox, natural.value.w, natural.value.h) : null,
)

const onLoad = (event: Event) => {
  const img = event.target as HTMLImageElement
  natural.value = { w: img.naturalWidth, h: img.naturalHeight }
}
</script>

<template>
  <div class="face-crop" :style="{ width: `${size}px`, height: `${size}px` }">
    <img
      v-if="!failed"
      :src="thumbnailUrl(face.hash, 'large')"
      :style="style ?? { visibility: 'hidden' }"
      alt="Face"
      loading="lazy"
      @load="onLoad"
      @error="failed = true"
    />
    <ScanFace v-if="failed || !style" class="placeholder" :size="Math.round(size / 3)" />
  </div>
</template>

<style scoped>
.face-crop {
  position: relative;
  overflow: hidden;
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--border-color);
}

img {
  position: absolute;
}

.placeholder {
  opacity: 0.3;
}
</style>
