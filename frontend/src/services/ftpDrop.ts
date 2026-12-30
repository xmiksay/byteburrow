import { client, getAllPages, unwrap } from '../utils/api'
import type { CreateFtpDropRequest, CreatedFtpDrop, FtpDrop } from '../types'

/** The caller's own FTP drops for scan-to-FTP devices (ADR 0018). */
export const ftpDropService = {
  list(): Promise<FtpDrop[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/user/me/ftp-drops', { params: { query: { page, per_page } } })),
    )
  },

  /** The returned `password` is shown exactly once — the server never returns it again. */
  create(body: CreateFtpDropRequest): Promise<CreatedFtpDrop> {
    return unwrap(client.POST('/api/user/me/ftp-drops', { body }))
  },

  revoke(id: string): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/user/me/ftp-drops/{id}', { params: { path: { id } } }))
  },
}
