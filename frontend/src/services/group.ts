import { client, getAllPages, unwrap } from '../utils/api'
import type { CreateGroupRequest, Group, UpdateGroupRequest } from '../types'

export const groupService = {
  getGroups(): Promise<Group[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/group', { params: { query: { page, per_page } } })),
    )
  },

  createGroup(body: CreateGroupRequest): Promise<Group> {
    return unwrap(client.POST('/api/group', { body }))
  },

  updateGroup(id: number, body: UpdateGroupRequest): Promise<Group> {
    return unwrap(client.PUT('/api/group/{id}', { params: { path: { id } }, body }))
  },

  async deleteGroup(id: number): Promise<void> {
    await unwrap(client.DELETE('/api/group/{id}', { params: { path: { id } } }))
  },
}
