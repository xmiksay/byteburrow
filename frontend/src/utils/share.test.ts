import { describe, it, expect, vi, afterEach } from 'vitest'
import type { Shared } from '../types'
import { shareStoragePath, shareRelativePath, sharedFileEntry } from './share'

describe('shareStoragePath', () => {
  it('joins the share root and the relative path', () => {
    expect(shareStoragePath('docs', 'a/b.txt')).toBe('docs/a/b.txt')
  })

  it('is the root itself for the share root', () => {
    expect(shareStoragePath('docs', '')).toBe('docs')
  })

  it('is the relative path for a storage-root share', () => {
    expect(shareStoragePath('', 'a')).toBe('a')
  })
})

describe('shareRelativePath', () => {
  it('strips the share root', () => {
    expect(shareRelativePath('docs', 'docs/a/b.txt')).toBe('a/b.txt')
  })

  it('maps the root itself to the empty path', () => {
    expect(shareRelativePath('docs', 'docs')).toBe('')
  })

  it('does not strip a sibling sharing the prefix', () => {
    expect(shareRelativePath('docs', 'docs2/a')).toBe('docs2/a')
  })

  it('keeps paths of a storage-root share', () => {
    expect(shareRelativePath('', 'a/b')).toBe('a/b')
  })
})

describe('sharedFileEntry', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('takes size and mtime from a HEAD, hash and thumbnail from the share', async () => {
    const headers = new Headers({
      'Content-Length': '42',
      'Last-Modified': 'Mon, 28 Dec 2026 10:00:00 GMT',
    })
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response(null, { status: 200, headers })))
    const share = {
      storage_id: '0193f6a0-7c1e-7d2a-9b3c-000000000001',
      path: 'docs/photo.jpg',
      hash: [0, 15, 255],
      has_thumbnail: true,
    } as unknown as Shared
    const entry = await sharedFileEntry(share)
    expect(entry).toMatchObject({
      path: 'docs/photo.jpg',
      entry_type: 'File',
      size: 42,
      modified_at: '2026-12-28T10:00:00.000Z',
      hash: [0, 15, 255],
      has_thumbnail: true,
    })
  })
})
