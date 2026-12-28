import type { ShareRequest, Shared } from '../types'
import { expiresInDaysPayload, isInvalidExpiry } from './shareExpiry'

/** What the share editor edits: recipients, public link, write access, expiry field. */
export interface ShareSettings {
  publicLink: boolean
  userIds: string[]
  groupIds: string[]
  canWrite: boolean
  /** The "Expiration (days)" field; `null` keeps the current expiry on update. */
  expiresInDays: number | string | null
}

/** A new share: private, read-only, expiring in a week. */
export const newShareSettings = (): ShareSettings => ({
  publicLink: false,
  userIds: [],
  groupIds: [],
  canWrite: false,
  expiresInDays: 7,
})

/** An existing share, its expiry untouched. */
export const shareSettingsOf = (share: Shared): ShareSettings => ({
  publicLink: share.has_public_link,
  userIds: [...(share.user_ids || [])],
  groupIds: [...(share.group_ids || [])],
  canWrite: share.can_write,
  expiresInDays: null,
})

export const sharePayload = (s: ShareSettings): ShareRequest => ({
  can_write: s.canWrite,
  expires_in_days: expiresInDaysPayload(s.expiresInDays),
  public_link: s.publicLink,
  user_ids: s.userIds,
  group_ids: s.groupIds,
})

/** A valid expiry and someone to share with (a recipient or the public link). */
export const canSubmitShare = (s: ShareSettings): boolean =>
  !isInvalidExpiry(s.expiresInDays) && (s.publicLink || s.userIds.length > 0 || s.groupIds.length > 0)
