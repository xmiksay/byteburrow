import { computed, ref, type Ref } from 'vue'
import type { DirectoryEntry } from '../types'
import { getBasename, sortEntries } from '../utils/file'

/** Name + tag filter over a directory listing; the result is sorted for display. */
export function useEntryFilter(entries: Ref<DirectoryEntry[]>) {
  const filterName = ref('')
  const filterTags = ref<string[]>([])

  const toggleFilterTag = (tagId: string) => {
    const idx = filterTags.value.indexOf(tagId)
    if (idx === -1) {
      filterTags.value.push(tagId)
    } else {
      filterTags.value.splice(idx, 1)
    }
  }

  const visibleEntries = computed(() => {
    let result = entries.value
    const nameQuery = filterName.value.trim().toLowerCase()
    if (nameQuery) {
      result = result.filter(e => getBasename(e.path).toLowerCase().includes(nameQuery))
    }
    if (filterTags.value.length > 0) {
      result = result.filter(e => filterTags.value.every(t => (e.tags ?? []).includes(t)))
    }
    return sortEntries(result)
  })

  return { filterName, filterTags, toggleFilterTag, visibleEntries }
}
