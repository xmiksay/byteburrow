import { computed, ref, type Ref } from 'vue'
import { photoService } from '../services/photo'
import { errorMessage } from '../utils/errors'
import type { Photo, PhotoFilter, PhotoSearchPage } from '../types'

export const SEARCH_PER_PAGE = 100

/** The selected date of the Photos page (`usePhotoDate`). */
export interface PhotoDate {
  year: Ref<number | null>
  month: Ref<number | null>
  day: Ref<number | null>
}

/**
 * What the Photos page shows: with a filter, the library-wide search
 * (`/api/photo/search`, page by page); otherwise — or when the server applied no
 * filter, e.g. a keyword of stopwords only — the photos of the selected date.
 *
 * Only the latest request lands: every `fetch` starts a new generation, and a response
 * of an older one (the filter changed mid-flight, back/forward firing both the date and
 * the filter watcher) is dropped, as is a "Load more" page that a newer `fetch` overtook.
 */
export function usePhotoListing(date: PhotoDate, filter: Ref<PhotoFilter>) {
  const photos = ref<Photo[]>([])
  const loading = ref(false)
  const loadingMore = ref(false)
  const error = ref<string | null>(null)
  /** `photos` are library search results (the server applied the filter). */
  const searching = ref(false)
  const total = ref(0)
  const page = ref(0)
  const totalPages = ref(0)
  const hasMore = computed(() => searching.value && page.value < totalPages.value)
  let generation = 0

  const listDate = (): Promise<Photo[]> => {
    const { year, month, day } = date
    if (year.value === null) return photoService.listAll()
    if (month.value === null) return photoService.listByYear(year.value)
    if (day.value === null) return photoService.listByMonth(year.value, month.value)
    return photoService.listByDay(year.value, month.value, day.value)
  }

  const take = (result: PhotoSearchPage) => {
    page.value = result.page
    totalPages.value = result.total_pages
    total.value = result.total
  }

  const fetch = async () => {
    const mine = ++generation
    const current = () => mine === generation
    loading.value = true
    loadingMore.value = false
    error.value = null
    try {
      if (Object.keys(filter.value).length > 0) {
        const result = await photoService.search(filter.value, 1, SEARCH_PER_PAGE)
        if (!current()) return
        if (result.filtered) {
          take(result)
          photos.value = result.items
          searching.value = true
          return
        }
      }
      const listed = await listDate()
      if (!current()) return
      photos.value = listed
      searching.value = false
    } catch (err) {
      if (current()) error.value = 'Failed to load photos: ' + errorMessage(err)
    } finally {
      if (current()) loading.value = false
    }
  }

  /** Append the next search page, skipping photos already shown. */
  const loadMore = async () => {
    if (!hasMore.value || loadingMore.value) return
    const mine = generation
    loadingMore.value = true
    try {
      const result = await photoService.search(filter.value, page.value + 1, SEARCH_PER_PAGE)
      if (mine !== generation) return
      take(result)
      const shown = new Set(photos.value.map((p) => p.hash))
      photos.value = [...photos.value, ...result.items.filter((p) => !shown.has(p.hash))]
    } catch (err) {
      if (mine === generation) error.value = 'Failed to load photos: ' + errorMessage(err)
    } finally {
      if (mine === generation) loadingMore.value = false
    }
  }

  return { photos, loading, loadingMore, error, searching, total, hasMore, fetch, loadMore }
}
