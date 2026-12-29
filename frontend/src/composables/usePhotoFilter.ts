import { computed, ref, watch } from 'vue'
import { useRoute, useRouter, type LocationQuery } from 'vue-router'
import type { PhotoFilter } from '../types'
import { isPaletteColor } from '../utils/photoColor'

const queryValue = (query: LocationQuery, name: string): string => {
  const v = query[name]
  return typeof v === 'string' ? v : ''
}

/** The API query for a keyword + colour selection: blanks and unknown colours left out. */
export const photoFilterQuery = (keyword: string, color: string): PhotoFilter => {
  const filter: PhotoFilter = {}
  const k = keyword.trim()
  if (k) filter.keyword = k
  if (isPaletteColor(color)) filter.color = color
  return filter
}

/**
 * The photo library's keyword search and colour filter, kept in the route query
 * (`/photos/2024?keyword=beach&color=blue`) next to the date params. `keyword` follows the
 * input as typed; `filter` — what the listing is fetched with — follows the route.
 */
export function usePhotoFilter() {
  const route = useRoute()
  const router = useRouter()

  const keyword = ref(queryValue(route.query, 'keyword'))
  const color = ref(queryValue(route.query, 'color'))

  const filter = computed(() =>
    photoFilterQuery(queryValue(route.query, 'keyword'), queryValue(route.query, 'color')),
  )
  const active = computed(() => Object.keys(filter.value).length > 0)

  /** Write the current selection to the route, keeping the date params and other query keys. */
  const apply = () => {
    const next = photoFilterQuery(keyword.value, color.value)
    const query: LocationQuery = { ...route.query }
    delete query.keyword
    delete query.color
    router.replace({ query: { ...query, ...next } })
  }

  /** Pick a colour, or clear it by picking the selected one again. */
  const toggleColor = (name: string) => {
    color.value = color.value === name ? '' : name
    apply()
  }

  const clear = () => {
    keyword.value = ''
    color.value = ''
    apply()
  }

  // Back/forward navigation changes the query under the inputs
  watch(
    [() => queryValue(route.query, 'keyword'), () => queryValue(route.query, 'color')],
    ([k, c]) => {
      if (route.name !== 'photos') return
      if (k.trim() !== keyword.value.trim()) keyword.value = k
      color.value = c
    },
  )

  return { keyword, color, filter, active, apply, toggleColor, clear }
}
