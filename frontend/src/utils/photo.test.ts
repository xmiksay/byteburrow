import { describe, it, expect } from 'vitest'
import { groupPhotosByDate, photoYears, photoMonths, dateInputValue } from './photo'
import type { Photo } from '../types'

const photo = (hash: string, date?: string): Photo => ({ hash, date, keywords: [] }) as unknown as Photo

describe('groupPhotosByDate', () => {
  it('groups by day in first-seen order, undated last as Unknown', () => {
    const groups = groupPhotosByDate([
      photo('a', '2024-05-02 10:00:00'),
      photo('b'),
      photo('c', '2024-05-02 11:00:00'),
      photo('d', '2024-05-01 09:00:00'),
    ])
    expect(groups.map(g => [g.date, g.photos.map(p => p.hash)])).toEqual([
      ['2024-05-02', ['a', 'c']],
      ['Unknown', ['b']],
      ['2024-05-01', ['d']],
    ])
  })
})

describe('photoYears / photoMonths', () => {
  const photos = [photo('a', '2023-11-02'), photo('b', '2024-03-01'), photo('c', '2024-11-05'), photo('d')]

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
