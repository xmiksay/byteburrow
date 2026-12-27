import { client, ensureOk, getAllPages, unwrap } from '../utils/api'
import { rawUrl } from '../utils/url'
import type {
  CreateStorageRequest,
  DirectoryListingResponse,
  MetaResponse,
  ShareRequest,
  Shared,
  Storage,
  UpdateStorageRequest,
} from '../types'

type Message = { message: string }

/** Storage, entry and share calls (ADR 0016): JSON paths travel in `?path=`. */
export const storageService = {
  getStorages(): Promise<Storage[]> {
    return getAllPages((page, per_page) =>
      unwrap(client.GET('/api/storage', { params: { query: { page, per_page } } })),
    )
  },

  createStorage(body: CreateStorageRequest): Promise<Storage> {
    return unwrap(client.POST('/api/storage', { body }))
  },

  updateStorage(id: number, body: UpdateStorageRequest): Promise<Storage> {
    return unwrap(client.PUT('/api/storage/{id}', { params: { path: { id } }, body }))
  },

  async deleteStorage(id: number): Promise<void> {
    await unwrap(client.DELETE('/api/storage/{id}', { params: { path: { id } } }))
  },

  scanStorage(id: number): Promise<{ created: number; queued: number }> {
    return unwrap(client.POST('/api/storage/{id}/scan', { params: { path: { id } } }))
  },

  async listDirectory(id: number, path = ''): Promise<DirectoryListingResponse> {
    return unwrap(
      client.GET('/api/storage/{id}/entries', { params: { path: { id }, query: { path } } }),
    )
  },

  async getFileContent(id: number, path: string): Promise<string> {
    const response = await fetch(rawUrl(id, path), { credentials: 'same-origin' })
    return (await ensureOk(response)).text()
  },

  async updateFileContent(id: number, path: string, content: string | Blob): Promise<Message> {
    const response = await fetch(rawUrl(id, path), {
      method: 'PUT',
      credentials: 'same-origin',
      body: content,
    })
    return (await ensureOk(response)).json()
  },

  createEntry(id: number, path: string, entry_type: 'File' | 'Directory'): Promise<Message> {
    return unwrap(
      client.POST('/api/storage/{id}/entries', {
        params: { path: { id } },
        body: { path, entry_type, notify: false },
      }),
    )
  },

  renameEntry(id: number, oldPath: string, newPath: string): Promise<Message> {
    return unwrap(
      client.PATCH('/api/storage/{id}/entries', {
        params: { path: { id }, query: { path: oldPath } },
        body: { path: newPath },
      }),
    )
  },

  removeEntry(id: number, path: string): Promise<Message> {
    return unwrap(
      client.DELETE('/api/storage/{id}/entries', { params: { path: { id }, query: { path } } }),
    )
  },

  updateEntryTags(id: number, path: string, tags: number[]): Promise<Message> {
    return unwrap(
      client.PUT('/api/storage/{id}/entries/tags', {
        params: { path: { id }, query: { path } },
        body: { tags },
      }),
    )
  },

  triggerHash(id: number, path: string): Promise<Message> {
    return unwrap(
      client.POST('/api/storage/{id}/hash', {
        params: { path: { id }, query: { path, mode: 'force' } },
      }),
    )
  },

  shareEntry(id: number, path: string, body: ShareRequest): Promise<Shared> {
    return unwrap(
      client.POST('/api/storage/{id}/shares', { params: { path: { id }, query: { path } }, body }),
    )
  },

  getShares(id: number, path: string): Promise<Shared[]> {
    return unwrap(
      client.GET('/api/storage/{id}/shares', { params: { path: { id }, query: { path } } }),
    )
  },

  getSharesWithMe(): Promise<Shared[]> {
    return unwrap(client.GET('/api/shares/with-me'))
  },

  getAllShares(): Promise<Shared[]> {
    return unwrap(client.GET('/api/shares'))
  },

  updateShare(shareId: number, body: ShareRequest): Promise<Shared> {
    return unwrap(
      client.PUT('/api/shares/{share_id}', { params: { path: { share_id: shareId } }, body }),
    )
  },

  deleteShare(shareId: number): Promise<Message> {
    return unwrap(
      client.DELETE('/api/shares/{share_id}', { params: { path: { share_id: shareId } } }),
    )
  },

  async getMeta(hash: number[]): Promise<MetaResponse | null> {
    if (!hash || hash.length === 0) return null
    const hex = Array.from(hash).map((b) => b.toString(16).padStart(2, '0')).join('')
    try {
      return await unwrap(client.GET('/api/storage/meta/{hash}', { params: { path: { hash: hex } } }))
    } catch {
      return null
    }
  },
}
