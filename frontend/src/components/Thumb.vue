<script setup lang="ts">
// Thumbnail image that falls back to the `fallback` slot (a file-type icon or
// placeholder) when the thumbnail is missing or fails to load (e.g. 404 when
// no thumbnail has been generated). Extra attributes go to the <img>.
import { ref, watch } from 'vue'

defineOptions({ inheritAttrs: false })

const props = defineProps<{
  src: string | null | undefined
  alt?: string
}>()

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
  <img v-if="src && !failed" v-bind="$attrs" :src="src" :alt="alt ?? ''" @error="failed = true" />
  <slot v-else name="fallback" />
</template>
