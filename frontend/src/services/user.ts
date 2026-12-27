import { client, getAllPages, unwrap } from '../utils/api'
import type { CreateUserRequest, UpdateUserRequest, User } from '../types'

export const userService = {
  getUsers(): Promise<User[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/user', { params: { query: { page, per_page } } })),
    )
  },

  createUser(body: CreateUserRequest): Promise<User> {
    return unwrap(client.POST('/api/user', { body }))
  },

  updateUser(id: number, body: UpdateUserRequest): Promise<User> {
    return unwrap(client.PUT('/api/user/{id}', { params: { path: { id } }, body }))
  },

  async deleteUser(id: number): Promise<void> {
    await unwrap(client.DELETE('/api/user/{id}', { params: { path: { id } } }))
  },

  async changePassword(id: number, password: string): Promise<void> {
    await unwrap(client.POST('/api/user/{id}/password', { params: { path: { id } }, body: { password } }))
  },
}
