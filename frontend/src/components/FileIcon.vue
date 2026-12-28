<script setup lang="ts">
// A bundled file-type icon (`/icons/{category}.svg`, #119), painted through a
// CSS mask so it takes `currentColor` like the inline Lucide icons — an SVG in
// an <img> could not inherit the text colour.
import { computed } from 'vue'
import type { FileCategory } from '../utils/file'
import { iconUrl } from '../utils/url'

const props = withDefaults(defineProps<{ category: FileCategory; size?: number }>(), { size: 18 })

const style = computed(() => ({
  '--icon-url': `url("${iconUrl(props.category)}")`,
  width: `${props.size}px`,
  height: `${props.size}px`,
}))
</script>

<template>
  <span class="file-icon" :data-category="category" role="img" :aria-label="category" :style="style" />
</template>

<style scoped>
.file-icon {
  display: inline-block;
  flex-shrink: 0;
  background-color: currentColor;
  -webkit-mask: var(--icon-url) center / contain no-repeat;
  mask: var(--icon-url) center / contain no-repeat;
}
</style>
