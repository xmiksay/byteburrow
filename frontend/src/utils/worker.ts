import type { Worker } from '../types'

export type WorkerState = 'connected' | 'offline' | 'never'

/** Whether a worker is connected now, was seen before, or never connected. */
export function workerState(worker: Pick<Worker, 'connected' | 'last_seen_at'>): WorkerState {
  if (worker.connected) return 'connected'
  return worker.last_seen_at ? 'offline' : 'never'
}

const UNITS: Array<[Intl.RelativeTimeFormatUnit, number]> = [
  ['day', 86400],
  ['hour', 3600],
  ['minute', 60],
]

/** "just now", "5 minutes ago", "3 days ago" — or "Never" when unset. */
export function lastSeenLabel(lastSeenAt: string | null | undefined, now: Date = new Date()): string {
  if (!lastSeenAt) return 'Never'
  const seconds = Math.max(0, (now.getTime() - new Date(lastSeenAt).getTime()) / 1000)
  const format = new Intl.RelativeTimeFormat('en', { numeric: 'auto' })
  for (const [unit, size] of UNITS) {
    if (seconds >= size) return format.format(-Math.floor(seconds / size), unit)
  }
  return 'just now'
}
