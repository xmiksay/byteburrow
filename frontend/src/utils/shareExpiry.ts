/**
 * `expires_in_days` of a share request from the dialog's "Expiration (days)"
 * field. `null` (left empty / untouched) is sent as absent: no expiry on
 * create, the share's *current* expiry kept on update. `0` means never.
 */
export function expiresInDaysPayload(days: number | string | null): number | undefined {
  if (days === null || days === '') return undefined
  const n = Math.floor(Number(days))
  return Number.isFinite(n) ? Math.max(0, n) : undefined
}
