import { client, getAllPages, unwrap } from '../utils/api'
import type { CreatedWorker, Worker } from '../types'

/** Processing-worker credentials (admin only, ADR 0010). */
export const workerService = {
  list(): Promise<Worker[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/admin/workers', { params: { query: { page, per_page } } })),
    )
  },

  /** The returned `token` is shown exactly once — the server never returns it again. */
  create(name: string): Promise<CreatedWorker> {
    return unwrap(client.POST('/api/admin/workers', { body: { name: name.trim() } }))
  },

  /** Deletes the worker; a live connection is dropped and its tasks go back to the queue. */
  revoke(id: string): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/admin/workers/{id}', { params: { path: { id } } }))
  },
}
