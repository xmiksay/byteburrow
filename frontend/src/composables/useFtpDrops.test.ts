import { describe, it, expect, afterEach, vi } from 'vitest'
import { useFtpDrops, isValidDropName, normalizeDropName, folderLabel } from './useFtpDrops'
import { ftpDropService } from '../services/ftpDrop'
import { storageService } from '../services/storage'
import type { FtpDrop, Storage } from '../api'

const uuid = (n: number) => `0193f6a0-7c1e-7d2a-9b3c-${n.toString().padStart(12, '0')}`

const storage = (n: number): Storage => ({
  id: uuid(n),
  name: `storage-${n}`,
  path: `/srv/${n}`,
  default_user: uuid(900),
  default_group: uuid(901),
  ignore_patterns: '',
  backend: 'local',
  dlna: false,
  follow_external_symlinks: false,
})

const drop = (n: number, name: string): FtpDrop => ({
  id: uuid(n),
  name,
  storage_id: uuid(100),
  storage_name: 'storage-100',
  folder: 'scans',
  created_at: '2026-12-29T10:00:00Z',
  last_used_at: null,
})

async function loaded(drops: FtpDrop[] = [], storages: Storage[] = [storage(100)]) {
  const list = vi.spyOn(ftpDropService, 'list').mockResolvedValue(drops)
  vi.spyOn(storageService, 'getStorages').mockResolvedValue(storages)
  const d = useFtpDrops()
  await d.load()
  return { d, list }
}

describe('drop name rule', () => {
  it('accepts the server shape after trimming and lowercasing', () => {
    expect(normalizeDropName('  Office-Printer ')).toBe('office-printer')
    expect(isValidDropName('Office-Printer')).toBe(true)
    expect(isValidDropName('a')).toBe(true)
    expect(isValidDropName('scan_2.x')).toBe(true)
    expect(isValidDropName('a'.repeat(32))).toBe(true)
  })

  it('refuses names the server would refuse', () => {
    expect(isValidDropName('')).toBe(false)
    expect(isValidDropName('-printer')).toBe(false)
    expect(isValidDropName('.hidden')).toBe(false)
    expect(isValidDropName('my printer')).toBe(false)
    expect(isValidDropName('drucker-büro')).toBe(false)
    expect(isValidDropName('a'.repeat(33))).toBe(false)
  })

  it('shows the root folder as /', () => {
    expect(folderLabel('')).toBe('/')
    expect(folderLabel('scans/office')).toBe('/scans/office')
  })
})

describe('useFtpDrops', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('loads drops and storages, preselecting a sole storage', async () => {
    const { d } = await loaded([drop(1, 'printer')])
    expect(d.drops.value.map((x) => x.name)).toEqual(['printer'])
    expect(d.storages.value).toHaveLength(1)
    expect(d.storageId.value).toBe(uuid(100))
    expect(d.error.value).toBeNull()
  })

  it('leaves the storage unpicked when there are several', async () => {
    const { d } = await loaded([], [storage(100), storage(101)])
    expect(d.storageId.value).toBe('')
    d.name.value = 'printer'
    expect(d.canCreate.value).toBe(false)
  })

  it('reports a failed load', async () => {
    vi.spyOn(ftpDropService, 'list').mockRejectedValue(new Error('boom'))
    vi.spyOn(storageService, 'getStorages').mockResolvedValue([])
    const d = useFtpDrops()
    await d.load()
    expect(d.error.value).toContain('boom')
    expect(d.loading.value).toBe(false)
  })

  it('flags an invalid name and blocks creating', async () => {
    const { d } = await loaded()
    d.name.value = 'my printer'
    expect(d.nameInvalid.value).toBe(true)
    expect(d.canCreate.value).toBe(false)
    const create = vi.spyOn(ftpDropService, 'create')
    await d.create()
    expect(create).not.toHaveBeenCalled()
  })

  it('creates with the normalized name, keeps the password and refreshes', async () => {
    const { d, list } = await loaded()
    const create = vi
      .spyOn(ftpDropService, 'create')
      .mockResolvedValue({ ...drop(2, 'printer'), password: 'Secret123' })
    list.mockResolvedValue([drop(2, 'printer')])
    d.name.value = ' Printer '
    d.folder.value = ' scans/office '

    await d.create()

    expect(create).toHaveBeenCalledWith({ name: 'printer', storage_id: uuid(100), folder: 'scans/office' })
    expect(d.created.value?.password).toBe('Secret123')
    expect(d.name.value).toBe('')
    expect(d.folder.value).toBe('')
    expect(d.drops.value.map((x) => x.name)).toEqual(['printer'])
    expect(d.creating.value).toBe(false)
  })

  it('keeps the form when creating fails', async () => {
    const { d } = await loaded()
    vi.spyOn(ftpDropService, 'create').mockRejectedValue(new Error('Folder does not exist'))
    d.name.value = 'printer'
    d.folder.value = 'missing'

    await d.create()

    expect(d.error.value).toBe('Failed to create FTP drop: Folder does not exist')
    expect(d.name.value).toBe('printer')
    expect(d.folder.value).toBe('missing')
    expect(d.created.value).toBeNull()
  })

  it('revokes, dropping the shown password of the revoked drop', async () => {
    const { d, list } = await loaded([drop(2, 'printer')])
    d.created.value = { ...drop(2, 'printer'), password: 'Secret123' }
    const revoke = vi.spyOn(ftpDropService, 'revoke').mockResolvedValue({ message: 'ok' })
    list.mockResolvedValue([])

    await d.revoke(drop(2, 'printer'))

    expect(revoke).toHaveBeenCalledWith(uuid(2))
    expect(d.created.value).toBeNull()
    expect(d.drops.value).toEqual([])
  })

  it('reports a failed revoke', async () => {
    const { d } = await loaded([drop(2, 'printer')])
    vi.spyOn(ftpDropService, 'revoke').mockRejectedValue(new Error('not found'))
    await d.revoke(drop(2, 'printer'))
    expect(d.error.value).toBe('Failed to revoke: not found')
    expect(d.drops.value).toHaveLength(1)
  })
})
