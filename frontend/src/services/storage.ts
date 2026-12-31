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

  updateStorage(id: string, body: UpdateStorageRequest): Promise<Storage> {
    return unwrap(client.PUT('/api/storage/{id}', { params: { path: { id } }, body }))
  },

  async deleteStorage(id: string): Promise<void> {
    await unwrap(client.DELETE('/api/storage/{id}', { params: { path: { id } } }))
  },

  scanStorage(id: string): Promise<{ created: number; queued: number }> {
    return unwrap(client.POST('/api/storage/{id}/scan', { params: { path: { id } } }))
  },

  async listDirectory(id: string, path = ''): Promise<DirectoryListingResponse> {
    return unwrap(
      client.GET('/api/storage/{id}/entries', { params: { path: { id }, query: { path } } }),
    )
  },

  async getFileContent(id: string, path: string): Promise<string> {
    const response = await fetch(rawUrl(id, path), { credentials: 'same-origin' })
    return (await ensureOk(response)).text()
  },

  async updateFileContent(id: string, path: string, content: string | Blob): Promise<Message> {
    const response = await fetch(rawUrl(id, path), {
      method: 'PUT',
      credentials: 'same-origin',
      body: content,
    })
    return (await ensureOk(response)).json()
  },

  createEntry(id: string, path: string, entry_type: 'File' | 'Directory'): Promise<Message> {
    return unwrap(
      client.POST('/api/storage/{id}/entries', {
        params: { path: { id } },
        body: { path, entry_type, notify: false },
      }),
    )
  },

  renameEntry(id: string, oldPath: string, newPath: string): Promise<Message> {
    return unwrap(
      client.PATCH('/api/storage/{id}/entries', {
        params: { path: { id }, query: { path: oldPath } },
        body: { path: newPath },
      }),
    )
  },

  removeEntry(id: string, path: string): Promise<Message> {
    return unwrap(
      client.DELETE('/api/storage/{id}/entries', { params: { path: { id }, query: { path } } }),
    )
  },

  updateEntryTags(id: string, path: string, tags: string[]): Promise<Message> {
    return unwrap(
      client.PUT('/api/storage/{id}/entries/tags', {
        params: { path: { id }, query: { path } },
        body: { tags },
      }),
    )
  },

  triggerHash(id: string, path: string): Promise<Message> {
    return unwrap(
      client.POST('/api/storage/{id}/hash', {
        params: { path: { id }, query: { path, mode: 'force' } },
      }),
    )
  },

  shareEntry(id: string, path: string, body: ShareRequest): Promise<Shared> {
    return unwrap(
      client.POST('/api/storage/{id}/shares', { params: { path: { id }, query: { path } }, body }),
    )
  },

  getShares(id: string, path: string): Promise<Shared[]> {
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

  updateShare(shareId: string, body: ShareRequest): Promise<Shared> {
    return unwrap(
      client.PUT('/api/shares/{share_id}', { params: { path: { share_id: shareId } }, body }),
    )
  },

  deleteShare(shareId: string): Promise<Message> {
    return unwrap(
      client.DELETE('/api/shares/{share_id}', { params: { path: { share_id: shareId } } }),
    )
  },

  getMeta(hash: number[]): Promise<MetaResponse | null> {
    if (!hash || hash.length === 0) return Promise.resolve(null)
    return storageService.getMetaHex(Array.from(hash).map((b) => b.toString(16).padStart(2, '0')).join(''))
  },

  /** The meta of the content with this hex hash; `null` when there is none or it is not reachable. */
  async getMetaHex(hex: string): Promise<MetaResponse | null> {
    try {
      return await unwrap(client.GET('/api/storage/meta/{hash}', { params: { path: { hash: hex } } }))
    } catch {
      return null
    }
  },
}
