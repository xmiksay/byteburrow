import { client, unwrap } from '../utils/api'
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
}
