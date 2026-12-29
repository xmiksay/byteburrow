import { describe, it, expect, vi, beforeEach } from 'vitest'
import { usePhotoSearch, SEARCH_PER_PAGE } from './usePhotoSearch'
import { photoService } from '../services/photo'
import type { Photo } from '../types'

vi.mock('../services/photo', () => ({ photoService: { search: vi.fn() } }))

const search = vi.mocked(photoService.search)

const photo = (hash: string): Photo => ({
  hash,
  storage_id: null,
  path: null,
  latitude: null,
  longitude: null,
  place: null,
  date: null,
  keywords: [],
  colors: [],
  has_thumbnail: false,
})

const page = (items: Photo[], n: number, pages: number, total: number) => ({
  items,
  page: n,
  per_page: SEARCH_PER_PAGE,
  total,
  total_pages: pages,
})

describe('usePhotoSearch', () => {
  beforeEach(() => {
    search.mockReset()
  })

  it('fetches the first page across the library and then the next ones', async () => {
    search.mockResolvedValueOnce(page([photo('a')], 1, 2, 2))
    const s = usePhotoSearch()

    expect(await s.first({ keyword: 'beach' })).toEqual([photo('a')])
    expect(search).toHaveBeenLastCalledWith({ keyword: 'beach' }, 1, SEARCH_PER_PAGE)
    expect(s.total.value).toBe(2)
    expect(s.hasMore.value).toBe(true)

    search.mockResolvedValueOnce(page([photo('b')], 2, 2, 2))
    expect(await s.next({ keyword: 'beach' })).toEqual([photo('b')])
    expect(search).toHaveBeenLastCalledWith({ keyword: 'beach' }, 2, SEARCH_PER_PAGE)
    expect(s.hasMore.value).toBe(false)
  })

  it('starts over with a new filter', async () => {
    search.mockResolvedValueOnce(page([photo('a')], 1, 3, 3))
    const s = usePhotoSearch()
    await s.first({ color: 'blue' })
    search.mockResolvedValueOnce(page([], 1, 1, 0))

    expect(await s.first({ color: 'red' })).toEqual([])
    expect(s.total.value).toBe(0)
    expect(s.hasMore.value).toBe(false)
  })
})
