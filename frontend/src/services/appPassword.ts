import { api } from '../utils/api'
import type { AppPassword, CreatedAppPassword, CreateAppPasswordRequest } from '../types'

const BASE = '/api/user/me/app-passwords'

/** The caller's own named per-device app passwords (ADR 0014). */
export const appPasswordService = {
  list(): Promise<AppPassword[]> {
    return api.getAll<AppPassword>(BASE)
  },

  /** The returned `token` is shown exactly once — the server never returns it again. */
  create(name: string): Promise<CreatedAppPassword> {
    const body: CreateAppPasswordRequest = { name: name.trim() }
    return api.post<CreatedAppPassword>(BASE, body)
  },

  revoke(id: number): Promise<{ message: string }> {
    return api.delete<{ message: string }>(`${BASE}/${id}`)
  },
}
