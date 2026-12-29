import { describe, it, expect, afterEach, vi } from 'vitest'
import { photoService } from './photo'
import { fetchCall, jsonResponse } from '../utils/fetchMock'

describe('photoService', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('lists without a filter as before', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse([])))
    vi.stubGlobal('fetch', fetchMock)

    await photoService.listByYear(2024)

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe('/api/photo/list/2024')
  })

  it('passes the keyword and colour filter as query params', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse([])))
    vi.stubGlobal('fetch', fetchMock)

    await photoService.listByDay(2024, 5, 2, { keyword: 'beach', color: 'sky blue' })
    await photoService.listAll({ color: 'red' })

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      '/api/photo/list/2024/5/2?keyword=beach&color=sky%20blue',
    )
    expect((await fetchCall(fetchMock.mock.calls[1])).url).toBe('/api/photo?color=red')
  })
})
