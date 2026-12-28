import { describe, it, expect, afterEach, vi } from 'vitest'
import { workerService } from './worker'
import { fetchCall, jsonResponse } from '../utils/fetchMock'

const P9 = '0193f6a0-7c1e-7d2a-9b3c-000000000009'

describe('workerService', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('lists every page of the workers', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        jsonResponse({
          items: [{ id: '0193f6a0-7c1e-7d2a-9b3c-000000000001', name: 'gpu-box', created_at: 'x', last_seen_at: null, connected: true }],
          page: 1,
          per_page: 200,
          total: 2,
          total_pages: 2,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [{ id: '0193f6a0-7c1e-7d2a-9b3c-000000000002', name: 'nas', created_at: 'y', last_seen_at: 'z', connected: false }],
          page: 2,
          per_page: 200,
          total: 2,
          total_pages: 2,
        }),
      )
    vi.stubGlobal('fetch', fetchMock)

    const items = await workerService.list()

    expect(items.map((i) => i.name)).toEqual(['gpu-box', 'nas'])
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: '/api/admin/workers?page=1&per_page=200',
      method: 'GET',
    })
  })

  it('posts a trimmed name and returns the one-time token', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ id: '0193f6a0-7c1e-7d2a-9b3c-000000000003', name: 'gpu-box', created_at: 'x', token: 'bbwrk_abc' }))
    vi.stubGlobal('fetch', fetchMock)

    const created = await workerService.create('  gpu-box  ')

    expect(created.token).toBe('bbwrk_abc')
    expect(await fetchCall(fetchMock.mock.calls[0])).toEqual({
      url: '/api/admin/workers',
      method: 'POST',
      body: { name: 'gpu-box' },
    })
  })

  it('revokes by id and surfaces API errors', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ error: `Worker with id ${P9} not found` }, false, 404))
    vi.stubGlobal('fetch', fetchMock)

    await expect(workerService.revoke(P9)).rejects.toThrow('not found')
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: `/api/admin/workers/${P9}`,
      method: 'DELETE',
    })
  })
})
