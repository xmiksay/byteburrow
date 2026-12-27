import { describe, it, expect } from 'vitest'
import { currentExpiry, expiresInDaysPayload, isInvalidExpiry } from './shareExpiry'

describe('expiresInDaysPayload', () => {
  it('omits an untouched or empty field, so an update keeps the expiry', () => {
    expect(expiresInDaysPayload(null)).toBeUndefined()
    expect(expiresInDaysPayload('')).toBeUndefined()
  })

  it('sends only a literal 0 as never and rounds fractions up', () => {
    expect(expiresInDaysPayload(0)).toBe(0)
    expect(expiresInDaysPayload('0')).toBe(0)
    expect(expiresInDaysPayload(7)).toBe(7)
    expect(expiresInDaysPayload('3')).toBe(3)
    expect(expiresInDaysPayload(2.1)).toBe(3)
    expect(expiresInDaysPayload(0.5)).toBe(1)
    expect(expiresInDaysPayload('0.01')).toBe(1)
  })

  it('refuses negative, non-numeric and too large values instead of "never"', () => {
    for (const bad of [-4, -0.5, '-1', 'abc', 36501, 1e300]) {
      expect(expiresInDaysPayload(bad)).toBeUndefined()
      expect(isInvalidExpiry(bad)).toBe(true)
    }
    for (const ok of [null, '', 0, 0.5, 36500]) {
      expect(isInvalidExpiry(ok)).toBe(false)
    }
  })
})

describe('currentExpiry', () => {
  const now = new Date('2026-06-01T12:00:00Z')

  it('says never without an expiry', () => {
    expect(currentExpiry(null, now)).toEqual({ text: 'Never', expired: false })
  })

  it('reads the zone-less server timestamp as UTC and flags a past one', () => {
    expect(currentExpiry('2026-06-01T11:59:00', now).expired).toBe(true)
    expect(currentExpiry('2026-06-01T12:01:00', now).expired).toBe(false)
    expect(currentExpiry('2026-06-01T11:59:00Z', now).expired).toBe(true)
  })
})
