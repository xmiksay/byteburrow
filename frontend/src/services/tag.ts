import { client, getAllPages, unwrap } from '../utils/api'
import type { CreateTagRequest, Tag, UpdateTagRequest } from '../types'

export const tagService = {
  getTags(): Promise<Tag[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/tag', { params: { query: { page, per_page } } })),
    )
  },

  createTag(body: CreateTagRequest): Promise<Tag> {
    return unwrap(client.POST('/api/tag', { body }))
  },

  updateTag(id: string, body: UpdateTagRequest): Promise<Tag> {
    return unwrap(client.PUT('/api/tag/{id}', { params: { path: { id } }, body }))
  },

  async deleteTag(id: string): Promise<void> {
    await unwrap(client.DELETE('/api/tag/{id}', { params: { path: { id } } }))
  },
}
