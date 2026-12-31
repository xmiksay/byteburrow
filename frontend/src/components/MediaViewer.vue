<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { useAuth } from '../composables/useAuth'
import { useTags } from '../composables/useTags'
import ViewerHeader from './viewer/ViewerHeader.vue'
import TagDialog from './TagDialog.vue'
import FileMetaPanel from './FileMetaPanel.vue'
import Thumb from './Thumb.vue'
import FileIcon from './FileIcon.vue'
import type { Storage, DirectoryEntry } from '../types'
import { isVideo as isVideoFile, isAudio as isAudioFile, isImage as isImageFile, getBasename, getThumbnailUrl, entryCategory } from '../utils/file'
import { rawUrl } from '../utils/url'

const { user } = useAuth()

const props = defineProps<{
  storage: Storage
  entry: DirectoryEntry
  /** The caller may change the entry's tags (a writable share, #112); admins always may. */
  canWrite?: boolean
}>()

const emit = defineEmits(['close'])

const isVideo = computed(() => isVideoFile(props.entry.path))
const isAudio = computed(() => isAudioFile(props.entry.path))
const isImg = computed(() => isImageFile(props.entry.path))

const mediaUrl = computed(() => rawUrl(props.storage.id, props.entry.path))

const isFullscreen = ref(false)
const showMeta = ref(false)

const { getTagName, fetchTags } = useTags()
const showTagsModal = ref(false)

const handleTagsUpdated = (newTags: string[]) => {
  props.entry.tags = newTags
}

onMounted(fetchTags)
</script>

<template>
  <div class="media-viewer-overlay" :class="{ fullscreen: isFullscreen }" @click.self="emit('close')">
    <div class="media-viewer-container glass-panel fade-in">
      <ViewerHeader
        v-model:show-meta="showMeta"
        v-model:fullscreen="isFullscreen"
        :entry="entry"
        :tag-name="getTagName"
        :can-tag="!!user?.admin || canWrite"
        :can-fullscreen="isVideo || isImg"
        @tags="showTagsModal = true"
        @close="emit('close')"
      >
        <template #icon>
          <FileIcon :category="entryCategory(entry)" :size="20" class="file-icon" />
        </template>
      </ViewerHeader>

      <div class="viewer-body" :class="{ 'with-sidebar': showMeta }">
        <div class="media-content">
          <div v-if="isImg" class="image-wrapper">
            <img :src="mediaUrl" :alt="getBasename(entry.path)" class="image-viewer" />
          </div>

          <div v-else-if="isVideo" class="video-wrapper">
            <video
              :src="mediaUrl"
              class="video-player"
              controls
              autoplay
            >
              Your browser does not support the video tag.
            </video>
          </div>

          <div v-else-if="isAudio" class="audio-wrapper">
            <div class="audio-art glass-panel">
              <Thumb :src="getThumbnailUrl(entry, 'large')" category="audio" :alt="getBasename(entry.path)" class="album-art">
                <template #fallback><FileIcon category="audio" :size="80" class="music-icon" /></template>
              </Thumb>
            </div>
            <audio
              :src="mediaUrl"
              class="audio-player"
              controls
              autoplay
            >
              Your browser does not support the audio tag.
            </audio>
          </div>
        </div>

        <aside v-if="showMeta" class="meta-sidebar">
          <FileMetaPanel :entry="entry" />
        </aside>
      </div>

      <footer class="viewer-footer">
        <div class="media-stats">
          <span>{{ isVideo ? 'Video' : isAudio ? 'Audio' : 'Image' }} Viewer</span>
          <span class="divider"></span>
          <span>{{ entry.size ? (entry.size / (1024 * 1024)).toFixed(2) + ' MB' : '' }}</span>
        </div>
      </footer>
    </div>

    <!-- Tags Dialog -->
    <TagDialog
      v-if="showTagsModal"
      :storage="storage"
      :entry="entry"
      @close="showTagsModal = false"
      @updated="handleTagsUpdated"
    />
  </div>
</template>

<style scoped>
.media-viewer-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.9);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 2001;
  padding: 40px;
  backdrop-filter: blur(12px);
  transition: all 0.3s ease;
}

.media-viewer-overlay.fullscreen {
  padding: 0;
}

.media-viewer-container {
  width: 100%;
  max-width: 1000px;
  max-height: 90vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-shadow: 0 25px 50px -12px rgba(0, 0, 0, 0.5);
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}

.fullscreen .media-viewer-container {
  max-width: 100%;
  max-height: 100%;
  border-radius: 0;
}

.viewer-body {
  flex: 1;
  display: flex;
  background: #000;
  position: relative;
  overflow: hidden;
}

.media-content {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
}

.meta-sidebar {
  width: 280px;
  flex-shrink: 0;
  background: rgba(15, 15, 25, 0.95);
  border-left: 1px solid var(--border-color);
  overflow-y: auto;
}

.image-wrapper {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
}

.image-viewer {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
}

.video-wrapper {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
}

.video-player {
  width: 100%;
  max-height: 100%;
  outline: none;
}

.audio-wrapper {
  width: 100%;
  max-width: 600px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 40px;
  padding: 40px;
}

.audio-art {
  width: 200px;
  height: 200px;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 24px;
  background: rgba(255, 255, 255, 0.03);
  position: relative;
}

.music-icon {
  color: var(--accent-color);
  opacity: 0.5;
  filter: drop-shadow(0 0 20px var(--accent-glow));
}

.album-art {
  width: 100%;
  height: 100%;
  object-fit: cover;
  border-radius: 20px;
  position: absolute;
  inset: 0;
}

.audio-player {
  width: 100%;
  height: 40px;
  border-radius: 8px;
  outline: none;
}

/* Customize audio player for modern look in Chrome/Webkit */
audio::-webkit-media-controls-enclosure {
  background-color: rgba(255, 255, 255, 0.8);
  backdrop-filter: blur(10px);
}

.viewer-footer {
  padding: 12px 24px;
  background: rgba(255, 255, 255, 0.02);
  border-top: 1px solid var(--border-color);
}

.media-stats {
  display: flex;
  align-items: center;
  gap: 12px;
  font-size: 0.875rem;
  color: var(--text-secondary);
}

.divider {
  width: 4px;
  height: 4px;
  background: var(--text-secondary);
  border-radius: 50%;
  opacity: 0.3;
}
</style>
