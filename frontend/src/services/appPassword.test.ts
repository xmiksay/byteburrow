import { describe, it, expect, afterEach, vi } from 'vitest'
import { appPasswordService } from './appPassword'
import { fetchCall, jsonResponse } from '../utils/fetchMock'

const P9 = '0193f6a0-7c1e-7d2a-9b3c-000000000009'

describe('appPasswordService', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it("lists every page of the caller's app passwords", async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        jsonResponse({
          items: [{ id: '0193f6a0-7c1e-7d2a-9b3c-000000000001', name: 'phone', created_at: 'x', last_used_at: null }],
          page: 1,
          per_page: 200,
          total: 2,
          total_pages: 2,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [{ id: '0193f6a0-7c1e-7d2a-9b3c-000000000002', name: 'laptop', created_at: 'y', last_used_at: 'z' }],
          page: 2,
          per_page: 200,
          total: 2,
          total_pages: 2,
        }),
      )
    vi.stubGlobal('fetch', fetchMock)

    const items = await appPasswordService.list()

    expect(items.map((i) => i.name)).toEqual(['phone', 'laptop'])
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: '/api/user/me/app-passwords?page=1&per_page=200',
      method: 'GET',
    })
  })

  it('posts a trimmed name and returns the one-time token', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ id: '0193f6a0-7c1e-7d2a-9b3c-000000000003', name: 'tablet', created_at: 'x', token: 'bbapp_abc' }))
    vi.stubGlobal('fetch', fetchMock)

    const created = await appPasswordService.create('  tablet  ')

    expect(created.token).toBe('bbapp_abc')
    expect(await fetchCall(fetchMock.mock.calls[0])).toEqual({
      url: '/api/user/me/app-passwords',
      method: 'POST',
      body: { name: 'tablet' },
    })
  })

  it('revokes by id and surfaces API errors', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ error: `App password with id ${P9} not found` }, false, 404))
    vi.stubGlobal('fetch', fetchMock)

    await expect(appPasswordService.revoke(P9)).rejects.toThrow('not found')
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: `/api/user/me/app-passwords/${P9}`,
      method: 'DELETE',
    })
  })
})
