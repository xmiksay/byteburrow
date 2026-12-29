import { describe, it, expect, afterEach, vi } from 'vitest'
import { faceService } from './face'
import { fetchCall, jsonResponse } from '../utils/fetchMock'

const C7 = '0193f6a0-7c1e-7d2a-9b3c-000000000007'
const F3 = '0193f6a0-7c1e-7d2a-9b3c-000000000003'
const F4 = '0193f6a0-7c1e-7d2a-9b3c-000000000004'
const C9 = '0193f6a0-7c1e-7d2a-9b3c-000000000009'
const F12 = '0193f6a0-7c1e-7d2a-9b3c-000000000012'

describe('faceService', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('queues a re-match and returns the 202 message', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ message: 'Face re-match queued' }, true, 202))
    vi.stubGlobal('fetch', fetchMock)

    const result = await faceService.rematch()

    expect(result.message).toBe('Face re-match queued')
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: '/api/face/rematch',
      method: 'POST',
    })
  })

  it('builds the refs query from the filters', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ items: [], page: 1, per_page: 50, total: 0, total_pages: 1 }))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.getRefs({ contact_id: C7, confirmed: true, unassigned: true }, 2, 25)

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      `/api/face/refs?page=2&per_page=25&contact_id=${C7}&confirmed=true&unassigned=true`,
    )
  })

  it('omits unset filters from the refs query', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ items: [], page: 1, per_page: 50, total: 0, total_pages: 1 }))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.getRefs()

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe('/api/face/refs?page=1&per_page=50')
  })

  it('sends contact_id only when confirming with an explicit contact', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse({ message: 'ok' })))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.confirmFace(F3)
    await faceService.confirmFace(F4, C9)

    const [first, second] = await Promise.all(fetchMock.mock.calls.map(fetchCall))
    expect(first).toEqual({ url: `/api/face/refs/${F3}/confirm`, method: 'POST', body: {} })
    expect(second).toEqual({ url: `/api/face/refs/${F4}/confirm`, method: 'POST', body: { contact_id: C9 } })
  })

  it('clears a label by assigning null', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ id: F12 }))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.assignFace(F12, { contact_id: null })

    expect(await fetchCall(fetchMock.mock.calls[0])).toEqual({
      url: `/api/face/refs/${F12}/assignment`,
      method: 'PUT',
      body: { contact_id: null },
    })
  })
})

describe('faceService clusters', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('lists clusters with paging and sample size', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ items: [], page: 2, per_page: 10, total: 0, total_pages: 1 }))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.getClusters(2, 10, 8)

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      '/api/face/clusters?page=2&per_page=10&sample=8',
    )
  })

  it('names a cluster with the contact and its revision, and removes a face from it', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse({})))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.nameCluster(F3, C7, 'rev1')
    await faceService.removeFromCluster(F3, F12)

    const [named, removed] = await Promise.all(fetchMock.mock.calls.map(fetchCall))
    expect(named).toEqual({ url: `/api/face/clusters/${F3}/name`, method: 'POST', body: { contact_id: C7, revision: 'rev1' } })
    expect(removed).toMatchObject({ url: `/api/face/clusters/${F3}/faces/${F12}`, method: 'DELETE' })
  })
})
