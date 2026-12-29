<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue'
import { Camera, Calendar, MapPin } from '@lucide/vue'
import { photoService } from '../services/photo'
import type { Photo } from '../types'
import { getBasename, thumbSrc } from '../utils/file'
import { errorMessage } from '../utils/errors'
import { groupPhotosByDate, photoYears, photoMonths } from '../utils/photo'
import { usePhotoDate } from '../composables/usePhotoDate'
import { usePhotoFilter } from '../composables/usePhotoFilter'
import { usePhotoSearch } from '../composables/usePhotoSearch'
import Thumb from './Thumb.vue'
import FileIcon from './FileIcon.vue'
import PhotoDateNav from './photos/PhotoDateNav.vue'
import PhotoLightbox from './photos/PhotoLightbox.vue'
import PhotoFilterBar from './photos/PhotoFilterBar.vue'

const photos = ref<Photo[]>([])
const loading = ref(false)
const error = ref<string | null>(null)
const lightboxPhoto = ref<Photo | null>(null)

const { year, month, day, select, label: dateLabel } = usePhotoDate()
const { keyword, color, filter, active: filterActive, apply, toggleColor, clear } = usePhotoFilter()
const { total: matches, hasMore, first: searchFirst, next: searchNext } = usePhotoSearch()
const loadingMore = ref(false)

// An active filter searches the whole library; without one, the selected date is listed
const fetchPhotos = async () => {
  try {
    loading.value = true
    error.value = null
    if (filterActive.value) {
      photos.value = await searchFirst(filter.value)
    } else if (year.value === null) {
      photos.value = await photoService.listAll(filter.value)
    } else if (day.value !== null && month.value !== null) {
      photos.value = await photoService.listByDay(year.value, month.value, day.value, filter.value)
    } else if (month.value !== null) {
      photos.value = await photoService.listByMonth(year.value, month.value, filter.value)
    } else {
      photos.value = await photoService.listByYear(year.value, filter.value)
    }
  } catch (err) {
    error.value = 'Failed to load photos: ' + errorMessage(err)
  } finally {
    loading.value = false
  }
}

const loadMore = async () => {
  try {
    loadingMore.value = true
    photos.value = [...photos.value, ...(await searchNext(filter.value))]
  } catch (err) {
    error.value = 'Failed to load photos: ' + errorMessage(err)
  } finally {
    loadingMore.value = false
  }
}

const photosByDate = computed(() => groupPhotosByDate(photos.value))
// Flat list in display order, for the lightbox's prev/next
const displayOrder = computed(() => photosByDate.value.flatMap(g => g.photos))

const formatDate = (dateStr: string) => {
  if (dateStr === 'Unknown') return dateStr
  const d = new Date(dateStr)
  return d.toLocaleDateString('en-US', { weekday: 'short', month: 'short', day: 'numeric' })
}

// The filter's values, not the object: it is rebuilt on every navigation, date-only ones too.
// While searching the date is not used, so only leaving the search refetches the date view.
watch([year, month, day], () => {
  if (!filterActive.value) fetchPhotos()
})
watch([() => filter.value.keyword, () => filter.value.color], () => {
  fetchPhotos()
})

onMounted(() => {
  fetchPhotos()
})
</script>

<template>
  <div class="photo-library">
    <div class="library-header">
      <PhotoDateNav
        v-if="!filterActive"
        :year="year"
        :month="month"
        :day="day"
        :years="photoYears(photos)"
        :months="photoMonths(photos)"
        @select="select"
      />
      <PhotoFilterBar
        v-model:keyword="keyword"
        :color="color"
        :active="filterActive"
        @apply="apply"
        @toggle-color="toggleColor"
        @clear="clear"
      />
    </div>

    <div v-if="error" class="error-state glass-panel fade-in">
      <p>{{ error }}</p>
      <button @click="fetchPhotos" class="btn-primary">Retry</button>
    </div>

    <div v-else-if="loading" class="loading-state">
      <div class="spinner"></div>
    </div>

    <div v-else-if="photos.length === 0" class="empty-state glass-panel fade-in">
      <Camera :size="48" style="opacity: 0.2" />
      <p>{{ filterActive ? 'No photos match the filter' : `No photos for ${dateLabel}` }}</p>
    </div>

    <div v-else class="photo-content fade-in">
      <p v-if="filterActive" class="search-summary">
        {{ matches }} photo{{ matches === 1 ? '' : 's' }} match across the library
      </p>
      <div v-for="group in photosByDate" :key="group.date" class="date-group">
        <div class="date-group-header">
          <Calendar :size="14" />
          <span>{{ formatDate(group.date) }}</span>
          <span class="photo-count">{{ group.photos.length }}</span>
        </div>
        <div class="photo-grid">
          <div
            v-for="photo in group.photos"
            :key="photo.hash"
            class="photo-card"
            @click="lightboxPhoto = photo"
          >
            <!-- The image icon shows until the worker has rendered the thumbnail -->
            <Thumb
              :src="thumbSrc(photo.hash, photo.has_thumbnail, 'small')"
              category="image"
              :alt="photo.path ? getBasename(photo.path) : photo.hash"
              loading="lazy"
            >
              <template #fallback><FileIcon category="image" :size="32" class="photo-placeholder" /></template>
            </Thumb>
            <div v-if="photo.latitude && photo.longitude" class="photo-location">
              <MapPin :size="10" />
            </div>
          </div>
        </div>
      </div>
      <button
        v-if="filterActive && hasMore"
        class="btn-secondary load-more"
        :disabled="loadingMore"
        @click="loadMore"
      >
        {{ loadingMore ? 'Loading…' : 'Load more' }}
      </button>
    </div>

    <PhotoLightbox v-model="lightboxPhoto" :photos="displayOrder" />
  </div>
</template>

<style scoped>
.photo-library {
  display: flex;
  flex-direction: column;
  gap: 20px;
  height: 100%;
}

.library-header {
  display: flex;
  gap: 12px;
  align-items: center;
  flex-wrap: wrap;
}

.loading-state {
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 80px;
}

.spinner {
  width: 32px;
  height: 32px;
  border: 3px solid rgba(255, 255, 255, 0.1);
  border-top-color: var(--accent-color);
  border-radius: 50%;
  animation: spin 1s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

.empty-state, .error-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 80px;
  gap: 16px;
  color: var(--text-secondary);
}

.photo-content {
  display: flex;
  flex-direction: column;
  gap: 24px;
  overflow-y: auto;
  flex: 1;
  scrollbar-width: none;
}

.photo-content::-webkit-scrollbar {
  display: none;
}

.search-summary {
  margin: 0;
  font-size: 0.85rem;
  color: var(--text-secondary);
}

.load-more {
  align-self: center;
}

.date-group-header {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 0.8rem;
  font-weight: 600;
  color: var(--text-secondary);
  padding: 0 4px;
  margin-bottom: 8px;
}

.photo-count {
  font-size: 0.7rem;
  padding: 1px 6px;
  background: rgba(255, 255, 255, 0.05);
  border-radius: 8px;
  font-weight: 400;
}

.photo-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(160px, 1fr));
  gap: 8px;
}

.photo-card {
  aspect-ratio: 1;
  border-radius: 8px;
  overflow: hidden;
  cursor: pointer;
  position: relative;
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid var(--border-color);
  transition: all 0.2s;
}

.photo-card:hover {
  border-color: var(--accent-color);
  transform: scale(1.02);
}

.photo-card img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.photo-placeholder {
  position: absolute;
  top: 50%;
  left: 50%;
  transform: translate(-50%, -50%);
  color: var(--text-secondary);
  opacity: 0.5;
}

.photo-location {
  position: absolute;
  z-index: 2;
  bottom: 4px;
  right: 4px;
  padding: 2px 4px;
  background: rgba(0, 0, 0, 0.6);
  border-radius: 4px;
  color: var(--accent-color);
  display: flex;
  align-items: center;
}

.fade-in {
  animation: fadeIn 0.3s ease-out;
}

@keyframes fadeIn {
  from { opacity: 0; transform: translateY(5px); }
  to { opacity: 1; transform: translateY(0); }
}

@media (max-width: 600px) {
  .photo-grid {
    grid-template-columns: repeat(auto-fill, minmax(100px, 1fr));
    gap: 4px;
  }
}
</style>
