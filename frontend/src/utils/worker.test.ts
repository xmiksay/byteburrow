import { describe, it, expect } from 'vitest'
import { lastSeenLabel, workerState } from './worker'

describe('workerState', () => {
  it('is connected while the worker holds a connection, whatever it was seen at', () => {
    expect(workerState({ connected: true, last_seen_at: null })).toBe('connected')
    expect(workerState({ connected: true, last_seen_at: '2026-01-01T00:00:00Z' })).toBe('connected')
  })

  it('is offline once seen, never before the first connection', () => {
    expect(workerState({ connected: false, last_seen_at: '2026-01-01T00:00:00Z' })).toBe('offline')
    expect(workerState({ connected: false, last_seen_at: null })).toBe('never')
    expect(workerState({ connected: false })).toBe('never')
  })
})

describe('lastSeenLabel', () => {
  const now = new Date('2026-12-28T12:00:00Z')

  it('says Never for a worker that never connected', () => {
    expect(lastSeenLabel(null, now)).toBe('Never')
    expect(lastSeenLabel(undefined, now)).toBe('Never')
  })

  it('rounds down to the largest whole unit', () => {
    expect(lastSeenLabel('2026-12-28T11:59:30Z', now)).toBe('just now')
    expect(lastSeenLabel('2026-12-28T11:55:00Z', now)).toBe('5 minutes ago')
    expect(lastSeenLabel('2026-12-28T10:30:00Z', now)).toBe('1 hour ago')
    expect(lastSeenLabel('2026-12-26T11:00:00Z', now)).toBe('2 days ago')
  })

  it('treats a timestamp ahead of the local clock as just now', () => {
    expect(lastSeenLabel('2026-12-28T12:00:10Z', now)).toBe('just now')
  })
})
