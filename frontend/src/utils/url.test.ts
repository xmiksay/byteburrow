import { describe, it, expect } from 'vitest'
import { encodePath, rawUrl, indexUrl, publicShareUrl } from './url'

describe('url helpers', () => {
  it('encodes every segment and keeps the separators', () => {
    expect(encodePath('a b/c#d/e?f/g%h')).toBe('a%20b/c%23d/e%3Ff/g%25h')
    expect(encodePath('/dir//file.txt/')).toBe('dir/file.txt')
    expect(encodePath('čaj & co.md')).toBe('%C4%8Daj%20%26%20co.md')
    expect(encodePath('')).toBe('')
  })

  it('round-trips names with #, ?, % and spaces', () => {
    for (const name of ['a #?% b.txt', '100% done?.md', '#hash', 'x?y=z&w']) {
      const url = new URL(rawUrl(1, `dir/${name}`), 'http://host')
      const segments = url.pathname.split('/').map(decodeURIComponent)
      expect(segments.slice(-2)).toEqual(['dir', name])
      expect(url.search).toBe('')
      expect(url.hash).toBe('')
    }
  })

  it('builds raw URLs, with ?download=1 for downloads', () => {
    expect(rawUrl(3, 'docs/report 1.pdf')).toBe('/api/storage/3/raw/docs/report%201.pdf')
    expect(rawUrl(3, 'docs/report 1.pdf', { download: true })).toBe(
      '/api/storage/3/raw/docs/report%201.pdf?download=1',
    )
  })

  it('builds index URLs with a trailing slash', () => {
    expect(indexUrl(2)).toBe('/api/storage/2/index/')
    expect(indexUrl(2, 'a b/c')).toBe('/api/storage/2/index/a%20b/c/')
  })

  it('points the public link at /s/{token}/, not the JSON API', () => {
    expect(publicShareUrl('abc123', 'https://cloud.example')).toBe('https://cloud.example/s/abc123/')
    expect(publicShareUrl('abc')).toBe(`${window.location.origin}/s/abc/`)
  })
})
