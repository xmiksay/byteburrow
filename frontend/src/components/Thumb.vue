<script setup lang="ts">
// A thumbnail image, or the file-type icon of `category` when there is none
// (`src` null: the listing says no thumbnail is stored) or it fails to load.
// The `fallback` slot replaces the default icon. Extra attributes go to the <img>.
import { ref, watch } from 'vue'
import FileIcon from './FileIcon.vue'
import type { FileCategory } from '../utils/file'

defineOptions({ inheritAttrs: false })

const props = withDefaults(
  defineProps<{
    src: string | null | undefined
    category: FileCategory
    alt?: string
    iconSize?: number
  }>(),
  { alt: '', iconSize: 18 },
)

const failed = ref(false)

// A reused instance pointed at another image gets a fresh attempt.
watch(
  () => props.src,
  () => {
    failed.value = false
  },
)
</script>

<template>
  <img v-if="src && !failed" v-bind="$attrs" :src="src" :alt="alt" @error="failed = true" />
  <slot v-else name="fallback">
    <FileIcon :category="category" :size="iconSize" />
  </slot>
</template>
