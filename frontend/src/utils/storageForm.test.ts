import { describe, it, expect } from 'vitest'
import {
  blankStorageForm,
  createStorageRequest,
  storageFormChecks,
  storageLocation,
  storageToForm,
  updateStorageRequest,
  type StorageForm,
} from './storageForm'
import type { Storage } from '../api'

const USER = '0193f6a0-7c1e-7d2a-9b3c-000000000001'
const GROUP = '0193f6a0-7c1e-7d2a-9b3c-000000000002'

const s3Storage: Storage = {
  id: '0193f6a0-7c1e-7d2a-9b3c-000000000003',
  name: 'bucket',
  description: null,
  path: '',
  default_user: USER,
  default_group: GROUP,
  ignore_patterns: '',
  backend: 's3',
  dlna: false,
  follow_external_symlinks: false,
  s3: {
    endpoint: 'http://garage.lan:3900',
    bucket: 'bb',
    prefix: 'photos',
    region: 'garage',
    access_key_id: 'GK123',
  },
}

const diskStorage: Storage = {
  ...s3Storage,
  name: 'disk',
  path: '/srv/data',
  backend: 'local',
  s3: null,
}

const s3Form = (): StorageForm => ({
  ...blankStorageForm(USER, GROUP),
  name: 'bucket',
  backend: 's3',
  s3: {
    endpoint: 'http://garage.lan:3900',
    bucket: 'bb',
    prefix: '',
    region: '',
    access_key_id: 'GK123',
    secret_access_key: 'shh',
  },
})

const failed = (checks: Array<[string, boolean, string]>) =>
  checks.filter(([, ok]) => !ok).map(([field]) => field)

describe('storageFormChecks', () => {
  it('asks a local storage for its path only', () => {
    const f = { ...blankStorageForm(USER, GROUP), name: 'disk' }
    expect(failed(storageFormChecks(f, true))).toEqual(['path'])
  })

  it('asks an S3 storage for its connection settings, not a path', () => {
    const f = { ...blankStorageForm(USER, GROUP), name: 'b', backend: 's3' as const }
    expect(failed(storageFormChecks(f, true))).toEqual([
      's3.endpoint',
      's3.bucket',
      's3.access_key_id',
      's3.secret_access_key',
    ])
  })

  it('needs the secret on create only and an http(s) endpoint', () => {
    const f = s3Form()
    f.s3.secret_access_key = ''
    expect(failed(storageFormChecks(f, false))).toEqual([])
    expect(failed(storageFormChecks(f, true))).toEqual(['s3.secret_access_key'])
    f.s3.endpoint = 'garage.lan:3900'
    expect(failed(storageFormChecks(f, false))).toEqual(['s3.endpoint'])
  })
})

describe('createStorageRequest', () => {
  it('sends a path for a local storage and no S3 settings', () => {
    const f = { ...blankStorageForm(USER, GROUP), name: ' disk ', path: '/srv/data' }
    expect(createStorageRequest(f)).toEqual({
      name: 'disk',
      backend: 'local',
      path: '/srv/data',
      default_user: USER,
      default_group: GROUP,
      dlna: false,
      follow_external_symlinks: false,
    })
  })

  it('sends S3 settings without a path, leaving an empty region to the server', () => {
    expect(createStorageRequest(s3Form())).toEqual({
      name: 'bucket',
      backend: 's3',
      default_user: USER,
      default_group: GROUP,
      dlna: false,
      s3: {
        endpoint: 'http://garage.lan:3900',
        bucket: 'bb',
        prefix: '',
        access_key_id: 'GK123',
        secret_access_key: 'shh',
      },
    })
  })
})

describe('storageToForm', () => {
  it('never pre-fills the secret', () => {
    const f = storageToForm(s3Storage)
    expect(f.backend).toBe('s3')
    expect(f.s3).toEqual({ ...s3Storage.s3, secret_access_key: '' })
  })
})

describe('updateStorageRequest', () => {
  it('leaves unchanged S3 settings out, so no connection check runs', () => {
    const f = storageToForm(s3Storage)
    f.name = 'renamed'
    const req = updateStorageRequest(f, s3Storage)
    expect(req).toEqual({
      name: 'renamed',
      default_user: USER,
      default_group: GROUP,
      dlna: false,
    })
    expect(req).not.toHaveProperty('path')
  })

  it('sends the settings without a secret when one changed (secret kept)', () => {
    const f = storageToForm(s3Storage)
    f.s3.bucket = 'other'
    expect(updateStorageRequest(f, s3Storage).s3).toEqual({
      endpoint: 'http://garage.lan:3900',
      bucket: 'other',
      prefix: 'photos',
      region: 'garage',
      access_key_id: 'GK123',
    })
  })

  it('sends the settings with a newly typed secret', () => {
    const f = storageToForm(s3Storage)
    f.s3.secret_access_key = 'new'
    expect(updateStorageRequest(f, s3Storage).s3?.secret_access_key).toBe('new')
  })

  it('sends the path of a local storage', () => {
    const f = storageToForm(diskStorage)
    f.path = '/srv/moved'
    expect(updateStorageRequest(f, diskStorage)).toEqual({
      name: 'disk',
      path: '/srv/moved',
      default_user: USER,
      default_group: GROUP,
      dlna: false,
      follow_external_symlinks: false,
    })
  })
})

describe('dlna flag', () => {
  it('is off for a new storage', () => {
    expect(blankStorageForm(USER, GROUP).dlna).toBe(false)
    expect(createStorageRequest(s3Form()).dlna).toBe(false)
  })

  it('is sent on create when ticked', () => {
    const f = { ...blankStorageForm(USER, GROUP), name: 'media', path: '/srv/media', dlna: true }
    expect(createStorageRequest(f).dlna).toBe(true)
  })

  it('round-trips through an edit, on and off', () => {
    const flagged = { ...diskStorage, dlna: true }
    const f = storageToForm(flagged)
    expect(f.dlna).toBe(true)
    expect(updateStorageRequest(f, flagged).dlna).toBe(true)
    f.dlna = false
    expect(updateStorageRequest(f, flagged).dlna).toBe(false)
  })
})

describe('follow_external_symlinks flag', () => {
  it('is off for a new storage and never sent for S3', () => {
    expect(blankStorageForm(USER, GROUP).follow_external_symlinks).toBe(false)
    const s3 = { ...s3Form(), follow_external_symlinks: true }
    expect(createStorageRequest(s3)).not.toHaveProperty('follow_external_symlinks')
    const f = storageToForm(s3Storage)
    f.follow_external_symlinks = true
    expect(updateStorageRequest(f, s3Storage)).not.toHaveProperty('follow_external_symlinks')
  })

  it('is sent for a local storage on create and round-trips through an edit', () => {
    const f = { ...blankStorageForm(USER, GROUP), name: 'd', path: '/srv/d', follow_external_symlinks: true }
    expect(createStorageRequest(f).follow_external_symlinks).toBe(true)
    const flagged = { ...diskStorage, follow_external_symlinks: true }
    const edit = storageToForm(flagged)
    expect(edit.follow_external_symlinks).toBe(true)
    expect(updateStorageRequest(edit, flagged).follow_external_symlinks).toBe(true)
    edit.follow_external_symlinks = false
    expect(updateStorageRequest(edit, flagged).follow_external_symlinks).toBe(false)
  })
})

describe('storageLocation', () => {
  it('shows the path or the bucket, prefix and endpoint', () => {
    expect(storageLocation(diskStorage)).toBe('/srv/data')
    expect(storageLocation(s3Storage)).toBe('s3://bb/photos @ http://garage.lan:3900')
  })
})
