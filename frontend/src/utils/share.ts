import type { DirectoryEntry, Shared } from '../types'
import { rawUrl } from './url'

// A recipient's view of a share is relative to the share root; the storage
// routes take storage paths (ADR 0016: recipients browse a share through
// `/api/storage/{storage_id}/…`).

/** Storage path of `relative` (a path inside the share). */
export const shareStoragePath = (root: string, relative: string): string =>
  [root, relative].filter(s => s).join('/')

/** Path inside the share of the storage path `path`. */
export const shareRelativePath = (root: string, path: string): string =>
  root && path.startsWith(`${root}/`) ? path.slice(root.length + 1) : root === path ? '' : path

/**
 * The shared file as the only entry; size and mtime come from a HEAD of its
 * raw bytes (the recipient may not list the directory holding it), the
 * hash and thumbnail presence from the share itself.
 */
export const sharedFileEntry = async (share: Shared): Promise<DirectoryEntry> => {
  const res = await fetch(rawUrl(share.storage_id, share.path), { method: 'HEAD' })
  if (!res.ok) throw new Error(`HTTP ${res.status}`)
  const lastModified = res.headers.get('Last-Modified')
  const modified_at = (lastModified ? new Date(lastModified) : new Date()).toISOString()
  return {
    path: share.path,
    entry_type: 'File',
    size: Number(res.headers.get('Content-Length') ?? 0),
    modified_at,
    created_at: modified_at,
    notify: false,
    hash: share.hash,
    has_thumbnail: share.has_thumbnail,
  }
}
