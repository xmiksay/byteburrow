import { client, unwrap } from '../utils/api'
import type { Photo } from '../types'

export const photoService = {
  listAll(): Promise<Photo[]> {
    return unwrap(client.GET('/api/photo'))
  },

  listByYear(year: number): Promise<Photo[]> {
    return unwrap(client.GET('/api/photo/list/{year}', { params: { path: { year } } }))
  },

  listByMonth(year: number, month: number): Promise<Photo[]> {
    return unwrap(client.GET('/api/photo/list/{year}/{month}', { params: { path: { year, month } } }))
  },

  listByDay(year: number, month: number, day: number): Promise<Photo[]> {
    return unwrap(
      client.GET('/api/photo/list/{year}/{month}/{day}', { params: { path: { year, month, day } } }),
    )
  },
}
