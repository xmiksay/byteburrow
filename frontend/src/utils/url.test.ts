import { describe, it, expect } from 'vitest'
import { encodePath, rawUrl, publicShareUrl, thumbnailUrl, iconUrl } from './url'

const S = '0193f6a0-7c1e-7d2a-9b3c-000000000003'

describe('url helpers', () => {
  it('encodes every segment and keeps the separators', () => {
    expect(encodePath('a b/c#d/e?f/g%h')).toBe('a%20b/c%23d/e%3Ff/g%25h')
    expect(encodePath('/dir//file.txt/')).toBe('dir/file.txt')
    expect(encodePath('čaj & co.md')).toBe('%C4%8Daj%20%26%20co.md')
    expect(encodePath('')).toBe('')
  })

  it('round-trips names with #, ?, % and spaces', () => {
    for (const name of ['a #?% b.txt', '100% done?.md', '#hash', 'x?y=z&w']) {
      const url = new URL(rawUrl(S, `dir/${name}`), 'http://host')
      const segments = url.pathname.split('/').map(decodeURIComponent)
      expect(segments.slice(-2)).toEqual(['dir', name])
      expect(url.search).toBe('')
      expect(url.hash).toBe('')
    }
  })

  it('builds raw URLs, with ?download=1 for downloads', () => {
    expect(rawUrl(S, 'docs/report 1.pdf')).toBe(`/api/storage/${S}/raw/docs/report%201.pdf`)
    expect(rawUrl(S, 'docs/report 1.pdf', { download: true })).toBe(
      `/api/storage/${S}/raw/docs/report%201.pdf?download=1`,
    )
  })

  it('points the public link at /s/{token}/, not the JSON API', () => {
    expect(publicShareUrl('abc123', 'https://cloud.example')).toBe('https://cloud.example/s/abc123/')
    expect(publicShareUrl('abc')).toBe(`${window.location.origin}/s/abc/`)
  })

  it('builds the public thumbnail and icon URLs', () => {
    expect(thumbnailUrl('ab'.repeat(32), 'mini')).toBe(`/thumbnail/${'ab'.repeat(32)}/mini`)
    expect(iconUrl('folder')).toBe('/icons/folder.svg')
  })
})
