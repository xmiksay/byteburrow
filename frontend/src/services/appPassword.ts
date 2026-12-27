import { client, getAllPages, unwrap } from '../utils/api'
import type { AppPassword, CreatedAppPassword } from '../types'

/** The caller's own named per-device app passwords (ADR 0014). */
export const appPasswordService = {
  list(): Promise<AppPassword[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/user/me/app-passwords', { params: { query: { page, per_page } } })),
    )
  },

  /** The returned `token` is shown exactly once — the server never returns it again. */
  create(name: string): Promise<CreatedAppPassword> {
    return unwrap(client.POST('/api/user/me/app-passwords', { body: { name: name.trim() } }))
  },

  revoke(id: number): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/user/me/app-passwords/{id}', { params: { path: { id } } }))
  },
}
