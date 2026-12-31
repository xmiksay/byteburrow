<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import {
  ChevronLeft,
  ChevronRight,
  MapPin,
  Tag as TagIcon,
  X,
} from "@lucide/vue";
import type { Photo } from "../../types";
import { getBasename, thumbSrc } from "../../utils/file";
import { formatPhotoDate, photoTagTarget } from "../../utils/photo";
import { photoService } from "../../services/photo";
import { errorMessage } from "../../utils/errors";
import TagDialog from "../TagDialog.vue";
import { rawUrl } from "../../utils/url";
import Thumb from "../Thumb.vue";
import FileIcon from "../FileIcon.vue";
import PhotoColorDots from "./PhotoColorDots.vue";

const props = defineProps<{
  /** The photos to step through, in display order. */
  photos: Photo[];
}>();

const photo = defineModel<Photo | null>({ required: true });

const index = computed(() => {
  if (!photo.value) return -1;
  return props.photos.findIndex((p) => p.hash === photo.value!.hash);
});

const originalUrl = computed(() =>
  photo.value?.storage_id && photo.value.path
    ? rawUrl(photo.value.storage_id, photo.value.path)
    : null,
);

// Tags are changed at the entry the photo is shown at, when the caller may write there (#112).
const tagTarget = computed(() =>
  photo.value ? photoTagTarget(photo.value) : null,
);
const tagging = ref<{ storageId: string; path: string; tags: string[] } | null>(
  null,
);

const openTags = async () => {
  const target = tagTarget.value;
  if (!target || !photo.value) return;
  try {
    tagging.value = {
      ...target,
      tags: await photoService.tags(photo.value.hash),
    };
  } catch (err) {
    alert("Failed to load tags: " + errorMessage(err));
  }
};

const prev = () => {
  if (index.value > 0) photo.value = props.photos[index.value - 1];
};

const next = () => {
  if (index.value >= 0 && index.value < props.photos.length - 1)
    photo.value = props.photos[index.value + 1];
};

const close = () => {
  photo.value = null;
};

const onKeydown = (e: KeyboardEvent) => {
  if (!photo.value || tagging.value) return;
  if (e.key === "ArrowLeft") prev();
  else if (e.key === "ArrowRight") next();
  else if (e.key === "Escape") close();
};

onMounted(() => window.addEventListener("keydown", onKeydown));
onUnmounted(() => window.removeEventListener("keydown", onKeydown));
</script>

<template>
  <div v-if="photo" class="lightbox-overlay" @click.self="close">
    <div class="lightbox-top-actions">
      <button
        v-if="tagTarget"
        class="lightbox-close"
        title="Manage Tags"
        @click="openTags"
      >
        <TagIcon :size="24" />
      </button>
      <button class="lightbox-close" @click="close">
        <X :size="24" />
      </button>
    </div>
    <button v-if="index > 0" class="lightbox-nav lightbox-prev" @click="prev">
      <ChevronLeft :size="28" />
    </button>
    <button
      v-if="index < photos.length - 1"
      class="lightbox-nav lightbox-next"
      @click="next"
    >
      <ChevronRight :size="28" />
    </button>
    <div class="lightbox-content">
      <img
        v-if="originalUrl"
        :src="originalUrl"
        :alt="photo.path ? getBasename(photo.path) : photo.hash"
      />
      <div v-else class="lightbox-thumb">
        <Thumb
          :key="photo.hash"
          :src="thumbSrc(photo.hash, photo.has_thumbnail, 'large')"
          category="image"
          :alt="photo.hash"
        >
          <template #fallback
            ><FileIcon category="image" :size="96" class="photo-placeholder"
          /></template>
        </Thumb>
      </div>
    </div>
    <div class="lightbox-info glass-panel">
      <p v-if="photo.path" class="lightbox-name">
        {{ getBasename(photo.path) }}
      </p>
      <p v-if="photo.date" class="lightbox-date">
        {{ formatPhotoDate(photo.date) }}
      </p>
      <p v-if="photo.latitude && photo.longitude" class="lightbox-gps">
        <MapPin :size="12" />
        {{ photo.latitude.toFixed(4) }}, {{ photo.longitude.toFixed(4) }}
      </p>
      <PhotoColorDots v-if="photo.colors.length > 0" :colors="photo.colors" />
      <div v-if="photo.keywords.length > 0" class="lightbox-keywords">
        <span v-for="kw in photo.keywords" :key="kw" class="keyword-pill">{{
          kw
        }}</span>
      </div>
    </div>
    <TagDialog
      v-if="tagging"
      :storage="{ id: tagging.storageId }"
      :entry="{ path: tagging.path, tags: tagging.tags }"
      @close="tagging = null"
    />
  </div>
</template>

<style scoped>
.lightbox-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.9);
  z-index: 4000;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 40px;
}

.lightbox-top-actions {
  position: absolute;
  top: 16px;
  right: 16px;
  display: flex;
  gap: 8px;
  z-index: 4001;
}

.lightbox-close {
  padding: 8px;
  background: rgba(255, 255, 255, 0.1);
  border: none;
  border-radius: 8px;
  color: var(--text-primary);
  cursor: pointer;
  transition: all 0.2s;
  display: flex;
  align-items: center;
}

.lightbox-close:hover {
  background: rgba(255, 255, 255, 0.2);
}

.lightbox-nav {
  position: absolute;
  top: 50%;
  transform: translateY(-50%);
  padding: 12px;
  background: rgba(255, 255, 255, 0.1);
  border: none;
  border-radius: 50%;
  color: var(--text-primary);
  cursor: pointer;
  z-index: 4001;
  transition: background 0.2s;
  display: flex;
  align-items: center;
}

.lightbox-nav:hover {
  background: rgba(255, 255, 255, 0.2);
}

.lightbox-prev {
  left: 16px;
}

.lightbox-next {
  right: 16px;
}

.lightbox-content {
  max-width: 90vw;
  max-height: 80vh;
  display: flex;
  align-items: center;
  justify-content: center;
}

.lightbox-content img {
  max-width: 100%;
  max-height: 80vh;
  object-fit: contain;
  border-radius: 8px;
}

.lightbox-thumb {
  position: relative;
  min-width: 200px;
  min-height: 200px;
}

.photo-placeholder {
  position: absolute;
  top: 50%;
  left: 50%;
  transform: translate(-50%, -50%);
  color: var(--text-secondary);
  opacity: 0.5;
}

.lightbox-info {
  position: absolute;
  bottom: 20px;
  left: 50%;
  transform: translateX(-50%);
  padding: 12px 20px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 0.8rem;
  max-width: 600px;
}

.lightbox-name {
  font-weight: 600;
  color: var(--text-primary);
}

.lightbox-date {
  color: var(--text-secondary);
}

.lightbox-gps {
  display: flex;
  align-items: center;
  gap: 4px;
  color: var(--accent-color);
  font-family: "JetBrains Mono", monospace;
  font-size: 0.75rem;
}

.lightbox-keywords {
  display: flex;
  gap: 4px;
  flex-wrap: wrap;
  margin-top: 4px;
}

.keyword-pill {
  font-size: 0.65rem;
  padding: 2px 6px;
  background: rgba(59, 130, 246, 0.15);
  color: var(--accent-color);
  border-radius: 4px;
  border: 1px solid rgba(59, 130, 246, 0.2);
}

@media (max-width: 600px) {
  .lightbox-overlay {
    padding: 10px;
  }
}
</style>
