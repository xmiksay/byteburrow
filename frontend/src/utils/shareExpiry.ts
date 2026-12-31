/**
 * The longest expiry the server accepts (100 years): the `maximum` of
 * `expires_in_days` in the OpenAPI schema, injected at build time.
 */
export const MAX_EXPIRES_IN_DAYS: number = __MAX_EXPIRES_IN_DAYS__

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
 * A server timestamp as a `Date`, read as UTC: one without a zone designator
 * (`2026-06-01T12:00:00`) would otherwise be local time to `new Date`.
 */
export function serverTime(timestamp: string): Date {
  const zoned = /(Z|[+-]\d{2}:?\d{2})$/i.test(timestamp)
  return new Date(zoned ? timestamp : `${timestamp}Z`)
}

/**
 * A share's current `expires_at` for display — the one place it is read
 * ({@link serverTime}): "Never" when unset, and whether it has already passed.
 */
export function currentExpiry(
  expiresAt: string | null | undefined,
  now: Date = new Date(),
): { text: string; expired: boolean } {
  if (!expiresAt) return { text: 'Never', expired: false }
  const at = serverTime(expiresAt)
  return {
    text: at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }),
    expired: at <= now,
  }
}
