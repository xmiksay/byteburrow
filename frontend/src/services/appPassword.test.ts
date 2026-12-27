import { describe, it, expect, afterEach, vi } from 'vitest'
import { appPasswordService } from './appPassword'

const jsonResponse = (body: unknown, ok = true, status = 200): Response =>
  ({ ok, status, json: () => Promise.resolve(body) }) as Response

describe('appPasswordService', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('lists every page of the caller\'s app passwords', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        jsonResponse({
          items: [{ id: 1, name: 'phone', created_at: 'x', last_used_at: null }],
          page: 1,
          per_page: 200,
          total: 2,
          total_pages: 2,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [{ id: 2, name: 'laptop', created_at: 'y', last_used_at: 'z' }],
          page: 2,
          per_page: 200,
          total: 2,
          total_pages: 2,
        }),
      )
    vi.stubGlobal('fetch', fetchMock)

    const items = await appPasswordService.list()

    expect(items.map((i) => i.name)).toEqual(['phone', 'laptop'])
    expect(fetchMock).toHaveBeenNthCalledWith(
      1,
      '/api/user/me/app-passwords?page=1&per_page=200',
      expect.objectContaining({ method: 'GET' }),
    )
  })

  it('posts a trimmed name and returns the one-time token', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse({ id: 3, name: 'tablet', created_at: 'x', token: 'bbapp_abc' }),
    )
    vi.stubGlobal('fetch', fetchMock)

    const created = await appPasswordService.create('  tablet  ')

    expect(created.token).toBe('bbapp_abc')
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/user/me/app-passwords',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ name: 'tablet' }) }),
    )
  })

  it('revokes by id and surfaces API errors', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValue(jsonResponse({ error: 'App password with id 9 not found' }, false, 404))
    vi.stubGlobal('fetch', fetchMock)

    await expect(appPasswordService.revoke(9)).rejects.toThrow('not found')
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/user/me/app-passwords/9',
      expect.objectContaining({ method: 'DELETE' }),
    )
  })
})
