import { describe, it, expect, afterEach, vi } from 'vitest'
import { ftpDropService } from './ftpDrop'
import { fetchCall, jsonResponse } from '../utils/fetchMock'

const ID = '0193f6a0-7c1e-7d2a-9b3c-000000000001'
const STORAGE = '0193f6a0-7c1e-7d2a-9b3c-000000000100'

const drop = (name: string) => ({
  id: ID,
  name,
  storage_id: STORAGE,
  storage_name: 'home',
  folder: 'scans',
  created_at: 'x',
  last_used_at: null,
})

describe('ftpDropService', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it("lists every page of the caller's drops", async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        jsonResponse({ items: [drop('printer')], page: 1, per_page: 200, total: 2, total_pages: 2 }),
      )
      .mockResolvedValueOnce(
        jsonResponse({ items: [drop('scanner')], page: 2, per_page: 200, total: 2, total_pages: 2 }),
      )
    vi.stubGlobal('fetch', fetchMock)

    const items = await ftpDropService.list()

    expect(items.map((i) => i.name)).toEqual(['printer', 'scanner'])
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: '/api/user/me/ftp-drops?page=1&per_page=200',
      method: 'GET',
    })
  })

  it('posts the drop and returns the one-time password', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ ...drop('printer'), password: 'Abc123' }))
    vi.stubGlobal('fetch', fetchMock)

    const created = await ftpDropService.create({ name: 'printer', storage_id: STORAGE, folder: 'scans' })

    expect(created.password).toBe('Abc123')
    expect(await fetchCall(fetchMock.mock.calls[0])).toEqual({
      url: '/api/user/me/ftp-drops',
      method: 'POST',
      body: { name: 'printer', storage_id: STORAGE, folder: 'scans' },
    })
  })

  it('revokes by id and surfaces API errors', async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ error: 'FTP drop not found' }, false, 404))
    vi.stubGlobal('fetch', fetchMock)

    await expect(ftpDropService.revoke(ID)).rejects.toThrow('not found')
    expect(await fetchCall(fetchMock.mock.calls[0])).toMatchObject({
      url: `/api/user/me/ftp-drops/${ID}`,
      method: 'DELETE',
    })
  })
})
