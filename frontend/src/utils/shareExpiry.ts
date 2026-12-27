/** The longest expiry the server accepts (100 years). */
export const MAX_EXPIRES_IN_DAYS = 36500

/**
 * `expires_in_days` of a share request from the dialog's "Expiration (days)"
 * field. `null` (left empty / untouched) is sent as absent: no expiry on
 * create, the share's *current* expiry kept on update. Only a literal `0`
 * means never; a fraction rounds *up* (0.5 → 1 day, never "never"); a
 * negative, non-numeric or too large value is refused (`undefined`, see
 * {@link isInvalidExpiry}) so it can never fail open.
 */
export function expiresInDaysPayload(days: number | string | null): number | undefined {
  if (days === null || days === '' || isInvalidExpiry(days)) return undefined
  return Math.ceil(Number(days))
}

/** The field holds something the dialog must not send. */
export function isInvalidExpiry(days: number | string | null): boolean {
  if (days === null || days === '') return false
  const n = Number(days)
  return !Number.isFinite(n) || n < 0 || Math.ceil(n) > MAX_EXPIRES_IN_DAYS
}

/**
 * A share's current `expires_at` (a UTC timestamp without a zone) for
 * display: "Never" when unset, and whether it has already passed.
 */
export function currentExpiry(
  expiresAt: string | null | undefined,
  now: Date = new Date(),
): { text: string; expired: boolean } {
  if (!expiresAt) return { text: 'Never', expired: false }
  const utc = /(Z|[+-]\d\d:?\d\d)$/.test(expiresAt) ? expiresAt : `${expiresAt}Z`
  const at = new Date(utc)
  return {
    text: at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }),
    expired: at <= now,
  }
}
