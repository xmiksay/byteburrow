// The storage create/edit form (ADR 0021): a local directory or an S3 bucket
// (MinIO/Garage). The S3 secret is write-only — the server never returns it —,
// so an edit shows it empty and an empty field keeps the stored one.
import type {
  CreateStorageRequest,
  S3SettingsRequest,
  Storage,
  StorageBackend,
  UpdateStorageRequest,
} from '../api'

export interface S3Form {
  endpoint: string
  bucket: string
  prefix: string
  region: string
  access_key_id: string
  secret_access_key: string
}

export interface StorageForm {
  name: string
  description: string
  backend: StorageBackend
  path: string
  default_user: string
  default_group: string
  /** Exposed read-only to the LAN by the UPnP/DLNA server (ADR 0022). */
  dlna: boolean
  /** Symlinks leaving the root are followed, read and write (ADR 0023; local only). */
  follow_external_symlinks: boolean
  s3: S3Form
}

const blankS3 = (): S3Form => ({
  endpoint: '',
  bucket: '',
  prefix: '',
  region: '',
  access_key_id: '',
  secret_access_key: '',
})

export const blankStorageForm = (defaultUser = '', defaultGroup = ''): StorageForm => ({
  name: '',
  description: '',
  backend: 'local',
  path: '',
  default_user: defaultUser,
  default_group: defaultGroup,
  dlna: false,
  follow_external_symlinks: false,
  s3: blankS3(),
})

/** The form of an existing storage; the secret field starts empty (kept). */
export const storageToForm = (storage: Storage): StorageForm => ({
  name: storage.name,
  description: storage.description || '',
  backend: storage.backend,
  path: storage.path,
  default_user: storage.default_user,
  default_group: storage.default_group,
  dlna: storage.dlna,
  follow_external_symlinks: storage.follow_external_symlinks,
  s3: storage.s3 ? { ...storage.s3, secret_access_key: '' } : blankS3(),
})

/** `useEditDialog.validate` checks; the secret is required only on create. */
export function storageFormChecks(
  f: StorageForm,
  creating: boolean,
): Array<[field: string, ok: boolean, message: string]> {
  const checks: Array<[string, boolean, string]> = [
    ['name', !!f.name.trim(), 'Name is required'],
    ['default_user', !!f.default_user, 'Default user is required'],
    ['default_group', !!f.default_group, 'Default group is required'],
  ]
  if (f.backend === 'local') {
    checks.push(['path', !!f.path.trim(), 'Path is required'])
    return checks
  }
  const s = f.s3
  checks.push(
    ['s3.endpoint', /^https?:\/\/\S+$/.test(s.endpoint.trim()), 'Endpoint must be an http(s):// URL'],
    ['s3.bucket', !!s.bucket.trim(), 'Bucket is required'],
    ['s3.access_key_id', !!s.access_key_id.trim(), 'Access key ID is required'],
    ['s3.secret_access_key', !creating || !!s.secret_access_key, 'Secret access key is required'],
  )
  return checks
}

/** The S3 settings as sent; an empty region or secret is left out (server default / kept). */
function s3Request(s: S3Form): S3SettingsRequest {
  const req: S3SettingsRequest = {
    endpoint: s.endpoint.trim(),
    bucket: s.bucket.trim(),
    prefix: s.prefix.trim(),
    access_key_id: s.access_key_id.trim(),
  }
  if (s.region.trim()) req.region = s.region.trim()
  if (s.secret_access_key) req.secret_access_key = s.secret_access_key
  return req
}

export function createStorageRequest(f: StorageForm): CreateStorageRequest {
  const req: CreateStorageRequest = {
    name: f.name.trim(),
    backend: f.backend,
    default_user: f.default_user,
    default_group: f.default_group,
    dlna: f.dlna,
  }
  if (f.description) req.description = f.description
  if (f.backend === 'local') {
    req.path = f.path
    req.follow_external_symlinks = f.follow_external_symlinks
  } else req.s3 = s3Request(f.s3)
  return req
}

/**
 * The update of `original`. S3 settings go only when one of them changed or a
 * new secret was typed: each one sent re-runs the server's connection check,
 * which a rename must not depend on.
 */
export function updateStorageRequest(f: StorageForm, original: Storage): UpdateStorageRequest {
  const req: UpdateStorageRequest = {
    name: f.name.trim(),
    default_user: f.default_user,
    default_group: f.default_group,
    dlna: f.dlna,
  }
  if (f.description) req.description = f.description
  if (original.backend === 'local') {
    req.path = f.path
    req.follow_external_symlinks = f.follow_external_symlinks
    return req
  }
  const s3 = s3Request(f.s3)
  const before = original.s3
  const changed =
    !before ||
    s3.secret_access_key !== undefined ||
    s3.endpoint !== before.endpoint ||
    s3.bucket !== before.bucket ||
    s3.prefix !== before.prefix ||
    s3.access_key_id !== before.access_key_id ||
    (s3.region ?? '') !== before.region
  if (changed) req.s3 = s3
  return req
}

/** Where a storage keeps its content, as shown in the storage table. */
export const storageLocation = (storage: Storage): string => {
  if (storage.backend === 'local') return storage.path
  const s = storage.s3
  if (!s) return 's3'
  return `s3://${s.bucket}${s.prefix ? `/${s.prefix}` : ''} @ ${s.endpoint}`
}
