import { computed, ref, watch, type Ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'

/**
 * Keeps a "root + path inside it" selection (a storage, a share) in sync with
 * a `/<route>/:<idParam>/:path` route: the URL is the source of truth, and
 * `onChange` runs whenever the selected root or path changes.
 */
export function useRoutedDirectory<T extends { id: string }>(
  routeName: string,
  idParam: string,
  onChange: () => void,
) {
  const route = useRoute()
  const router = useRouter()

  const roots = ref([]) as Ref<T[]>
  const selected = ref(null) as Ref<T | null>
  const currentPath = ref('')

  const pathSegments = computed(() => currentPath.value.split('/').filter(s => s))

  // Ids are UUIDs, which the API serves lowercase; the route accepts either
  // case, so normalize before comparing.
  const routeId = () => (route.params[idParam] as string | undefined)?.toLowerCase() || undefined
  const routePath = () => (route.params.path as string) || ''

  const go = (id: string, path: string) =>
    router.push({ name: routeName, params: { [idParam]: id, path } })

  /** Install the loaded roots; select the one in the URL, else redirect to the first. */
  const setRoots = (list: T[]) => {
    roots.value = list
    const id = routeId()
    const found = id ? list.find(r => r.id === id) : undefined
    if (found) {
      selected.value = found
      currentPath.value = routePath()
      onChange()
    } else if (list.length > 0) {
      router.replace({ name: routeName, params: { [idParam]: list[0].id, path: '' } })
    }
  }

  const selectRoot = (id: string) => {
    if (roots.value.some(r => r.id === id)) go(id, '')
  }

  const navigateTo = (path: string) => {
    if (selected.value) go(selected.value.id, path)
  }

  const navigateUp = () => {
    const segments = pathSegments.value
    if (segments.length === 0) return
    navigateTo(segments.slice(0, -1).join('/'))
  }

  // React to route changes (back/forward navigation, programmatic pushes)
  watch(
    () => [route.params[idParam], route.params.path],
    () => {
      if (route.name !== routeName) return
      const id = routeId()
      const path = routePath()
      if (id && id !== selected.value?.id) {
        const found = roots.value.find(r => r.id === id)
        if (found) {
          selected.value = found
          currentPath.value = path
          onChange()
        }
      } else if (path !== currentPath.value) {
        currentPath.value = path
        onChange()
      }
    },
  )

  return { roots, selected, currentPath, pathSegments, setRoots, selectRoot, navigateTo, navigateUp }
}
