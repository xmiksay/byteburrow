import type { Photo } from '../types'

/**
 * Photos grouped by the UTC day of their `date` ("Unknown" without one), in input order.
 * `date` is RFC 3339 in UTC (`2024-05-02T10:00:00Z`), so its first ten characters are the day
 * the server's year / month / day listings bucket it under.
 */
export const groupPhotosByDate = (photos: Photo[]): { date: string; photos: Photo[] }[] => {
  const map = new Map<string, Photo[]>()
  for (const p of photos) {
    const key = p.date ? p.date.slice(0, 10) : 'Unknown'
    if (!map.has(key)) {
      map.set(key, [])
    }
    map.get(key)!.push(p)
  }
  return Array.from(map, ([date, items]) => ({ date, photos: items }))
}

/** Distinct values of one `YYYY-MM-…` date field (0 = year, 1 = month) over the photos. */
const dateParts = (photos: Photo[], index: number): number[] => {
  const values = new Set<number>()
  for (const p of photos) {
    if (p.date) {
      const parts = p.date.split('-')
      if (parts.length > index) {
        values.add(parseInt(parts[index]))
      }
    }
  }
  return Array.from(values)
}

/** Years the photos were taken in, newest first. */
export const photoYears = (photos: Photo[]) => dateParts(photos, 0).sort((a, b) => b - a)

/** Months (1–12) the photos were taken in, ascending. */
export const photoMonths = (photos: Photo[]) => dateParts(photos, 1).sort((a, b) => a - b)

/**
 * When a photo was taken, for display. Shown in UTC: without an EXIF offset the server stores the
 * camera's civil time as UTC, so the UTC wall clock is what the camera showed.
 */
export const formatPhotoDate = (date: string): string =>
  new Date(date).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short', timeZone: 'UTC' })

export const monthName = (m: number) =>
  new Date(2000, m - 1).toLocaleDateString('en-US', { month: 'short' })

/** `<input type="date">` value for a (partial) date selection; missing parts are the 1st. */
export const dateInputValue = (year: number | null, month: number | null, day: number | null): string => {
  if (year === null) return ''
  const y = String(year).padStart(4, '0')
  if (month === null) return `${y}-01-01`
  const m = String(month).padStart(2, '0')
  if (day === null) return `${y}-${m}-01`
  return `${y}-${m}-${String(day).padStart(2, '0')}`
}

/**
 * Where the caller can change a photo's tags: the entry it is shown at, when the server says they
 * may write there (`can_write`, #112 — admins, whole-storage users and writable-share recipients);
 * `null` otherwise, or for a photo no entry is shown for.
 */
export const photoTagTarget = (photo: Photo): { storageId: string; path: string } | null =>
  photo.can_write && photo.storage_id && photo.path ? { storageId: photo.storage_id, path: photo.path } : null
