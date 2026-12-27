import { client, unwrap } from '../utils/api'
import type { components } from '../api'

export type Health = components['schemas']['HealthResponse']
export type Version = components['schemas']['VersionResponse']

export const systemService = {
  health(): Promise<Health> {
    return unwrap(client.GET('/api/health'))
  },

  version(): Promise<Version> {
    return unwrap(client.GET('/api/version'))
  },
}
