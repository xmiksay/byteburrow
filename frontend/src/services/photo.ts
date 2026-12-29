import { client, unwrap } from '../utils/api'
import type { PhotoSearchPage } from '../api'
import type { Photo, PhotoFilter } from '../types'

export const photoService = {
  listAll(filter: PhotoFilter = {}): Promise<Photo[]> {
    return unwrap(client.GET('/api/photo', { params: { query: filter } }))
  },

  listByYear(year: number, filter: PhotoFilter = {}): Promise<Photo[]> {
    return unwrap(client.GET('/api/photo/list/{year}', { params: { path: { year }, query: filter } }))
  },

  listByMonth(year: number, month: number, filter: PhotoFilter = {}): Promise<Photo[]> {
    return unwrap(
      client.GET('/api/photo/list/{year}/{month}', { params: { path: { year, month }, query: filter } }),
    )
  },

  listByDay(year: number, month: number, day: number, filter: PhotoFilter = {}): Promise<Photo[]> {
    return unwrap(
      client.GET('/api/photo/list/{year}/{month}/{day}', {
        params: { path: { year, month, day }, query: filter },
      }),
    )
  },

  /** One page of the photos matching `filter` across the whole library, newest first. */
  search(filter: PhotoFilter, page = 1, perPage = 100): Promise<PhotoSearchPage> {
    return unwrap(
      client.GET('/api/photo/search', { params: { query: { ...filter, page, per_page: perPage } } }),
    )
  },
}
