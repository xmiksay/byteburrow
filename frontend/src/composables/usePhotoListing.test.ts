import { describe, it, expect, vi, beforeEach } from 'vitest'
import { ref } from 'vue'
import { usePhotoListing, SEARCH_PER_PAGE } from './usePhotoListing'
import { photoService } from '../services/photo'
import type { Photo, PhotoFilter, PhotoSearchPage } from '../types'

vi.mock('../services/photo', () => ({
  photoService: {
    search: vi.fn(),
    listAll: vi.fn(),
    listByYear: vi.fn(),
    listByMonth: vi.fn(),
    listByDay: vi.fn(),
  },
}))

const svc = vi.mocked(photoService)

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
  can_write: false,
})

const page = (hashes: string[], n = 1, pages = 1, filtered = true): PhotoSearchPage => ({
  items: hashes.map(photo),
  page: n,
  per_page: SEARCH_PER_PAGE,
  total: hashes.length,
  total_pages: pages,
  filtered,
})

/** A promise resolved by hand, to finish requests out of order. */
const deferred = <T>() => {
  let resolve!: (v: T) => void
  const promise = new Promise<T>((r) => (resolve = r))
  return { promise, resolve }
}

const setup = (filter: PhotoFilter = {}) => {
  const f = ref<PhotoFilter>(filter)
  const date = { year: ref<number | null>(2024), month: ref<number | null>(5), day: ref<number | null>(null) }
  return { f, date, listing: usePhotoListing(date, f) }
}

const hashes = (photos: Photo[]) => photos.map((p) => p.hash)

describe('usePhotoListing', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })

  it('lists the selected date without a filter, passing no filter', async () => {
    svc.listByMonth.mockResolvedValue([photo('m')])
    const { listing } = setup()
    await listing.fetch()

    expect(svc.listByMonth).toHaveBeenCalledWith(2024, 5)
    expect(svc.search).not.toHaveBeenCalled()
    expect(hashes(listing.photos.value)).toEqual(['m'])
    expect(listing.searching.value).toBe(false)
  })

  it('searches the whole library while a filter is active', async () => {
    svc.search.mockResolvedValue(page(['a', 'b'], 1, 2))
    const { listing } = setup({ keyword: 'beach' })
    await listing.fetch()

    expect(svc.search).toHaveBeenCalledWith({ keyword: 'beach' }, 1, SEARCH_PER_PAGE)
    expect(svc.listByMonth).not.toHaveBeenCalled()
    expect(hashes(listing.photos.value)).toEqual(['a', 'b'])
    expect(listing.searching.value).toBe(true)
    expect(listing.hasMore.value).toBe(true)
  })

  it('keeps the date view when the server applied no filter (stopwords only)', async () => {
    svc.search.mockResolvedValue(page(['everything'], 1, 1, false))
    svc.listByMonth.mockResolvedValue([photo('m')])
    const { listing } = setup({ keyword: 'the' })
    await listing.fetch()

    expect(hashes(listing.photos.value)).toEqual(['m'])
    expect(listing.searching.value).toBe(false)
    expect(listing.hasMore.value).toBe(false)
  })

  it('drops a stale response when a newer request started', async () => {
    const slow = deferred<PhotoSearchPage>()
    svc.search.mockReturnValueOnce(slow.promise)
    svc.search.mockResolvedValueOnce(page(['new']))
    const { f, listing } = setup({ keyword: 'beach' })
    const first = listing.fetch()
    f.value = { keyword: 'forest' }
    await listing.fetch()
    slow.resolve(page(['old']))
    await first

    expect(hashes(listing.photos.value)).toEqual(['new'])
    expect(listing.loading.value).toBe(false)
  })

  it('drops a stale date listing overtaken by a search', async () => {
    const slow = deferred<Photo[]>()
    svc.listByMonth.mockReturnValueOnce(slow.promise)
    svc.search.mockResolvedValue(page(['hit']))
    const { f, listing } = setup()
    const first = listing.fetch()
    f.value = { color: 'blue' }
    await listing.fetch()
    slow.resolve([photo('month')])
    await first

    expect(hashes(listing.photos.value)).toEqual(['hit'])
    expect(listing.searching.value).toBe(true)
  })

  it('appends the next page once, skipping photos already shown', async () => {
    svc.search.mockResolvedValueOnce(page(['a', 'b'], 1, 2))
    svc.search.mockResolvedValueOnce(page(['b', 'c'], 2, 2))
    const { listing } = setup({ keyword: 'beach' })
    await listing.fetch()
    await listing.loadMore()

    expect(svc.search).toHaveBeenLastCalledWith({ keyword: 'beach' }, 2, SEARCH_PER_PAGE)
    expect(hashes(listing.photos.value)).toEqual(['a', 'b', 'c'])
    expect(listing.hasMore.value).toBe(false)
    await listing.loadMore()
    expect(svc.search).toHaveBeenCalledTimes(2)
  })

  it('drops a "Load more" page that a new fetch overtook', async () => {
    svc.search.mockResolvedValueOnce(page(['a'], 1, 2))
    const more = deferred<PhotoSearchPage>()
    svc.search.mockReturnValueOnce(more.promise)
    svc.search.mockResolvedValueOnce(page(['x'], 1, 1))
    const { f, listing } = setup({ keyword: 'beach' })
    await listing.fetch()
    const appending = listing.loadMore()
    f.value = { keyword: 'forest' }
    await listing.fetch()
    more.resolve(page(['b'], 2, 2))
    await appending

    expect(hashes(listing.photos.value)).toEqual(['x'])
  })
})
