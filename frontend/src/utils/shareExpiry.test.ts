import { describe, it, expect } from 'vitest'
import { expiresInDaysPayload } from './shareExpiry'

describe('expiresInDaysPayload', () => {
  it('omits an untouched or empty field, so an update keeps the expiry', () => {
    expect(expiresInDaysPayload(null)).toBeUndefined()
    expect(expiresInDaysPayload('')).toBeUndefined()
  })

  it('sends 0 to clear the expiry and whole positive days to set one', () => {
    expect(expiresInDaysPayload(0)).toBe(0)
    expect(expiresInDaysPayload(7)).toBe(7)
    expect(expiresInDaysPayload('3')).toBe(3)
    expect(expiresInDaysPayload(2.7)).toBe(2)
    expect(expiresInDaysPayload(-4)).toBe(0)
    expect(expiresInDaysPayload('abc')).toBeUndefined()
  })
})
