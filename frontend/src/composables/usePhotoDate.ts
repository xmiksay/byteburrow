import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'

/**
 * The photo library's year / month / day selection, kept in the
 * `/photos/:year?/:month?/:day?` route. `/photos` with no params opens the
 * current month.
 */
export function usePhotoDate() {
  const route = useRoute()
  const router = useRouter()

  const year = ref<number | null>(null)
  const month = ref<number | null>(null)
  const day = ref<number | null>(null)

  const param = (name: string) => {
    const v = route.params[name] ? parseInt(route.params[name] as string) : null
    return v && !isNaN(v) ? v : null
  }

  const initFromRoute = () => {
    year.value = param('year')
    month.value = param('month')
    day.value = param('day')
  }

  if (!route.params.year) {
    const now = new Date()
    year.value = now.getFullYear()
    month.value = now.getMonth() + 1
  } else {
    initFromRoute()
  }

  /** Select a date; a part is only kept when the parts above it are set. */
  const select = (y: number | null, m: number | null = null, d: number | null = null) => {
    year.value = y
    month.value = y === null ? null : m
    day.value = month.value === null ? null : d
    const params: Record<string, string> = {}
    if (year.value !== null) {
      params.year = String(year.value)
      if (month.value !== null) {
        params.month = String(month.value)
        if (day.value !== null) {
          params.day = String(day.value)
        }
      }
    }
    router.replace({ name: 'photos', params, query: route.query })
  }

  const label = computed(() => {
    if (year.value === null) return 'All Photos'
    if (day.value !== null && month.value !== null) {
      const d = new Date(year.value, month.value - 1, day.value)
      return d.toLocaleDateString('en-US', { year: 'numeric', month: 'long', day: 'numeric' })
    }
    if (month.value !== null) {
      const d = new Date(year.value, month.value - 1)
      return d.toLocaleDateString('en-US', { year: 'numeric', month: 'long' })
    }
    return String(year.value)
  })

  // Sync state when navigating back/forward. Watch the values, not `route.params`: a query-only
  // change (the keyword / colour filter) must not reset the default month on a bare `/photos`.
  watch([() => route.params.year, () => route.params.month, () => route.params.day], () => {
    if (route.name !== 'photos') return
    initFromRoute()
  })

  return { year, month, day, select, label }
}
