import { describe, it, expect } from 'vitest'
import { newShareSettings, shareSettingsOf, sharePayload, canSubmitShare } from './shareSettings'
import type { Shared } from '../types'

describe('shareSettings', () => {
  it('maps the editor state to the request body', () => {
    const s = { ...newShareSettings(), userIds: [2], canWrite: true, expiresInDays: '1.5' }
    expect(sharePayload(s)).toEqual({
      can_write: true,
      expires_in_days: 2,
      public_link: false,
      user_ids: [2],
      group_ids: [],
    })
  })

  it('loads an existing share with its expiry untouched', () => {
    const share = { id: 1, has_public_link: true, user_ids: [3], group_ids: null, can_write: false } as unknown as Shared
    const s = shareSettingsOf(share)
    expect(s).toEqual({ publicLink: true, userIds: [3], groupIds: [], canWrite: false, expiresInDays: null })
    expect(sharePayload(s).expires_in_days).toBeUndefined()
  })

  it('needs a recipient or the public link, and a valid expiry', () => {
    const s = newShareSettings()
    expect(canSubmitShare(s)).toBe(false)
    expect(canSubmitShare({ ...s, groupIds: [1] })).toBe(true)
    expect(canSubmitShare({ ...s, publicLink: true })).toBe(true)
    expect(canSubmitShare({ ...s, publicLink: true, expiresInDays: -1 })).toBe(false)
  })
})
