import { ref } from 'vue'
import { tagService } from '../services/tag'
import type { Tag } from '../types'

/** The tag catalogue, for rendering tag ids as names. */
export function useTags() {
  const allTags = ref<Tag[]>([])

  const fetchTags = async () => {
    try {
      allTags.value = await tagService.getTags()
    } catch (err) {
      console.error('Failed to fetch tags:', err)
    }
  }

  const getTagName = (tagId: string) =>
    allTags.value.find(t => t.id === tagId)?.name || `Tag ${tagId}`

  return { allTags, fetchTags, getTagName }
}
