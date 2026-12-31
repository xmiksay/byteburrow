import { describe, it, expect } from 'vitest'
import { groupPhotosByDate, photoYears, photoMonths, dateInputValue, formatPhotoDate, photoTagTarget } from './photo'
import type { Photo } from '../types'

const photo = (hash: string, date?: string): Photo => ({ hash, date, keywords: [] }) as unknown as Photo

describe('groupPhotosByDate', () => {
  it('groups by day in first-seen order, undated last as Unknown', () => {
    const groups = groupPhotosByDate([
      photo('a', '2024-05-02T10:00:00Z'),
      photo('b'),
      photo('c', '2024-05-02T23:30:00Z'),
      photo('d', '2024-05-01T09:00:00Z'),
    ])
    expect(groups.map(g => [g.date, g.photos.map(p => p.hash)])).toEqual([
      ['2024-05-02', ['a', 'c']],
      ['Unknown', ['b']],
      ['2024-05-01', ['d']],
    ])
  })
})

describe('formatPhotoDate', () => {
  it('shows the UTC wall clock, whatever the viewer zone', () => {
    const shown = formatPhotoDate('2024-05-02T23:30:00Z')
    expect(shown).toContain('2024')
    expect(shown).toMatch(/11:30|23:30/)
  })
})

describe('photoYears / photoMonths', () => {
  const photos = [photo('a', '2023-11-02T08:00:00Z'), photo('b', '2024-03-01T00:00:00Z'), photo('c', '2024-11-05T12:00:00Z'), photo('d')]

  it('lists distinct years newest first', () => {
    expect(photoYears(photos)).toEqual([2024, 2023])
  })

  it('lists distinct months ascending', () => {
    expect(photoMonths(photos)).toEqual([3, 11])
  })
})

describe('dateInputValue', () => {
  it('is empty without a year', () => {
    expect(dateInputValue(null, null, null)).toBe('')
  })

  it('fills missing parts with the 1st', () => {
    expect(dateInputValue(2024, null, null)).toBe('2024-01-01')
    expect(dateInputValue(2024, 3, null)).toBe('2024-03-01')
    expect(dateInputValue(2024, 3, 7)).toBe('2024-03-07')
  })
})

describe('photoTagTarget', () => {
  const shown = (can_write: boolean, storage_id: string | null, path: string | null): Photo =>
    ({ hash: 'h', can_write, storage_id, path }) as unknown as Photo

  it('is the shown entry when the caller may write there', () => {
    expect(photoTagTarget(shown(true, 's1', 'docs/a.jpg'))).toEqual({ storageId: 's1', path: 'docs/a.jpg' })
  })

  it('is null for a read-only photo', () => {
    expect(photoTagTarget(shown(false, 's1', 'docs/a.jpg'))).toBeNull()
  })

  it('is null for a writable photo no entry is shown for', () => {
    expect(photoTagTarget(shown(true, null, null))).toBeNull()
    expect(photoTagTarget(shown(true, 's1', null))).toBeNull()
  })
})
