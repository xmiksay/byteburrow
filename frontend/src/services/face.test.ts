import { describe, it, expect, afterEach, vi } from 'vitest'
import { faceService } from './face'
import { fetchCall, jsonResponse } from '../utils/fetchMock'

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

    await faceService.getRefs({ contact_id: 7, confirmed: true, unassigned: true }, 2, 25)

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      '/api/face/refs?page=2&per_page=25&contact_id=7&confirmed=true&unassigned=true',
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

    await faceService.confirmFace(3)
    await faceService.confirmFace(4, 9)

    const [first, second] = await Promise.all(fetchMock.mock.calls.map(fetchCall))
    expect(first).toEqual({ url: '/api/face/refs/3/confirm', method: 'POST', body: {} })
    expect(second).toEqual({ url: '/api/face/refs/4/confirm', method: 'POST', body: { contact_id: 9 } })
  })

  it('clears a label by assigning null', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ id: 1 }))
    vi.stubGlobal('fetch', fetchMock)

    await faceService.assignFace(12, { contact_id: null })

    expect(await fetchCall(fetchMock.mock.calls[0])).toEqual({
      url: '/api/face/refs/12/assignment',
      method: 'PUT',
      body: { contact_id: null },
    })
  })
})
