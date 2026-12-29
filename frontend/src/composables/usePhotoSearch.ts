import { computed, ref } from 'vue'
import { photoService } from '../services/photo'
import type { Page } from '../api'
import type { Photo, PhotoFilter } from '../types'

export const SEARCH_PER_PAGE = 100

/**
 * The photo library's search across every date (`/api/photo/search`): the first page of a
 * filter's matches, then more pages on request. A page may come back short of
 * `SEARCH_PER_PAGE` (photos reached only through a share outside it are left out), so
 * `hasMore` follows the server's page count, not the number of photos shown.
 */
export function usePhotoSearch() {
  const page = ref(0)
  const totalPages = ref(0)
  const total = ref(0)
  const hasMore = computed(() => page.value < totalPages.value)

  const take = (result: Page<Photo>): Photo[] => {
    page.value = result.page
    totalPages.value = result.total_pages
    total.value = result.total
    return result.items
  }

  /** The first page of `filter`'s matches. */
  const first = async (filter: PhotoFilter): Promise<Photo[]> =>
    take(await photoService.search(filter, 1, SEARCH_PER_PAGE))

  /** The page after the last one taken. */
  const next = async (filter: PhotoFilter): Promise<Photo[]> =>
    take(await photoService.search(filter, page.value + 1, SEARCH_PER_PAGE))

  return { total, hasMore, first, next }
}
