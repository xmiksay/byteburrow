import { describe, it, expect, afterEach, vi } from 'vitest'
import { useFaceClusters, ContactKeptError, CLUSTERS_PER_PAGE, SAMPLE_FACES } from './useFaceClusters'
import { faceService } from '../services/face'
import type { FaceCluster, FaceRef, Page } from '../api'

const uuid = (n: number) => `0193f6a0-7c1e-7d2a-9b3c-${n.toString().padStart(12, '0')}`
const CONTACT = uuid(900)

const face = (n: number, cluster: string): FaceRef => ({
  id: uuid(n),
  hash: 'ab'.repeat(32),
  face_index: 0,
  bbox: { x: 0.1, y: 0.1, w: 0.2, h: 0.2 },
  score: 0.9,
  confirmed: false,
  pinned: false,
  cluster_id: cluster,
})

const cluster = (n: number, size: number, sample = size): FaceCluster => ({
  id: uuid(n),
  size,
  revision: `rev-${n}-${size}`,
  faces: Array.from({ length: sample }, (_, i) => face(n * 100 + i, uuid(n))),
})

const page = (items: FaceCluster[], total = items.length, p = 1): Page<FaceCluster> => ({
  items,
  page: p,
  per_page: CLUSTERS_PER_PAGE,
  total,
  total_pages: Math.ceil(total / CLUSTERS_PER_PAGE),
})

async function loaded(items: FaceCluster[], total = items.length) {
  const list = vi.spyOn(faceService, 'getClusters').mockResolvedValue(page(items, total))
  const c = useFaceClusters()
  await c.load(1)
  return { c, list }
}

describe('useFaceClusters', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('loads a page with the sample size', async () => {
    const { c, list } = await loaded([cluster(1, 3), cluster(2, 2)])
    expect(list).toHaveBeenCalledWith(1, CLUSTERS_PER_PAGE, SAMPLE_FACES)
    expect(c.clusters.value.map((x) => x.size)).toEqual([3, 2])
    expect(c.total.value).toBe(2)
    expect(c.error.value).toBeNull()
  })

  it('reports a failed load', async () => {
    vi.spyOn(faceService, 'getClusters').mockRejectedValue(new Error('boom'))
    const c = useFaceClusters()
    await c.load()
    expect(c.error.value).toContain('boom')
    expect(c.loading.value).toBe(false)
  })

  it('drops a named cluster and returns the count', async () => {
    const a = cluster(1, 3)
    const { c } = await loaded([a, cluster(2, 2)])
    const nameMock = vi
      .spyOn(faceService, 'nameCluster')
      .mockResolvedValue({ contact_id: CONTACT, named: 3 })

    expect(await c.name(a, CONTACT)).toBe(3)
    expect(nameMock).toHaveBeenCalledWith(a.id, CONTACT, a.revision)
    expect(c.clusters.value.map((x) => x.id)).toEqual([uuid(2)])
    expect(c.total.value).toBe(1)
    expect(c.busyId.value).toBeNull()
  })

  it('creates the contact before naming with it', async () => {
    const a = cluster(1, 2)
    const { c } = await loaded([a])
    const created = { id: CONTACT, name: 'Alice', confirmed_faces: 0, total_faces: 0 }
    const create = vi.spyOn(faceService, 'createContact').mockResolvedValue(created)
    const nameMock = vi
      .spyOn(faceService, 'nameCluster')
      .mockResolvedValue({ contact_id: CONTACT, named: 2 })

    expect(await c.nameAsNew(a, '  Alice ')).toEqual(created)
    expect(create).toHaveBeenCalledWith({ name: 'Alice' })
    expect(nameMock).toHaveBeenCalledWith(a.id, CONTACT, a.revision)
    expect(c.clusters.value).toEqual([])
  })

  it('keeps a created contact and says so when naming the cluster then fails', async () => {
    const a = cluster(1, 2)
    const { c, list } = await loaded([a])
    const created = { id: CONTACT, name: 'Alice', confirmed_faces: 0, total_faces: 0 }
    vi.spyOn(faceService, 'createContact').mockResolvedValue(created)
    vi.spyOn(faceService, 'nameCluster').mockRejectedValue(new Error('The cluster changed'))
    const grown = cluster(1, 3)
    list.mockResolvedValue(page([grown]))

    const err = await c.nameAsNew(a, 'Alice').catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ContactKeptError)
    expect((err as ContactKeptError).contact).toEqual(created)
    expect((err as Error).message).toContain('Created the contact "Alice"')
    expect((err as Error).message).toContain('The cluster changed')
    expect((err as Error).message).toContain('Pick "Alice"')
    // Reloaded for the new revision, nothing dropped, not busy.
    expect(list).toHaveBeenCalledTimes(2)
    expect(c.clusters.value[0]!.revision).toBe(grown.revision)
    expect(c.busyId.value).toBeNull()
  })

  it('reports a failed contact creation as such, without naming', async () => {
    const a = cluster(1, 2)
    const { c } = await loaded([a])
    vi.spyOn(faceService, 'createContact').mockRejectedValue(new Error('taken'))
    const nameMock = vi.spyOn(faceService, 'nameCluster')

    const err = await c.nameAsNew(a, 'Alice').catch((e: unknown) => e)
    expect(err).not.toBeInstanceOf(ContactKeptError)
    expect((err as Error).message).toBe('taken')
    expect(nameMock).not.toHaveBeenCalled()
    expect(c.clusters.value).toHaveLength(1)
  })

  it('keeps the cluster, reloads and clears busy when naming fails', async () => {
    const a = cluster(1, 2)
    const { c, list } = await loaded([a])
    vi.spyOn(faceService, 'nameCluster').mockRejectedValue(new Error('403'))

    await expect(c.name(a, CONTACT)).rejects.toThrow('403')
    expect(list).toHaveBeenCalledTimes(2)
    expect(c.clusters.value).toHaveLength(1)
    expect(c.busyId.value).toBeNull()
  })

  it('reloads a cluster that changed since it was listed, for its new revision', async () => {
    const a = cluster(1, 2)
    const { c, list } = await loaded([a])
    vi.spyOn(faceService, 'nameCluster').mockRejectedValue(new Error('The cluster changed'))
    const grown = cluster(1, 3)
    list.mockResolvedValue(page([grown]))

    await expect(c.name(a, CONTACT)).rejects.toThrow('changed')
    expect(c.clusters.value[0]!.revision).toBe(grown.revision)
    expect(c.clusters.value[0]!.size).toBe(3)
  })

  it('removes a face and reloads the cluster for its new revision', async () => {
    const a = cluster(1, 3)
    const { c, list } = await loaded([a])
    const remove = vi.spyOn(faceService, 'removeFromCluster').mockResolvedValue(a.faces[0]!)
    const shrunk = { ...cluster(1, 2), faces: a.faces.slice(1) }
    list.mockResolvedValue(page([shrunk]))

    await c.removeFace(a, a.faces[0]!.id)
    expect(remove).toHaveBeenCalledWith(a.id, a.faces[0]!.id)
    expect(list).toHaveBeenCalledTimes(2)
    expect(c.clusters.value[0]!.size).toBe(2)
    expect(c.clusters.value[0]!.revision).toBe(shrunk.revision)
    expect(c.clusters.value[0]!.faces.map((f) => f.id)).toEqual([a.faces[1]!.id, a.faces[2]!.id])
  })

  it('drops a cluster left with a single face, without reloading', async () => {
    const a = cluster(1, 2)
    const { c, list } = await loaded([a, cluster(2, 2)])
    vi.spyOn(faceService, 'removeFromCluster').mockResolvedValue(a.faces[0]!)

    await c.removeFace(a, a.faces[0]!.id)
    expect(c.clusters.value.map((x) => x.id)).toEqual([uuid(2)])
    expect(c.total.value).toBe(1)
    expect(list).toHaveBeenCalledTimes(1)
  })

  it('refills from the server once the page is emptied but more remain', async () => {
    const a = cluster(1, 2)
    const { c, list } = await loaded([a], CLUSTERS_PER_PAGE + 1)
    c.page.value = 2
    vi.spyOn(faceService, 'nameCluster').mockResolvedValue({ contact_id: CONTACT, named: 2 })
    list.mockResolvedValue(page([cluster(3, 2)], CLUSTERS_PER_PAGE, 1))

    await c.name(a, CONTACT)
    // One cluster fewer: the last page is now page 1.
    expect(list).toHaveBeenLastCalledWith(1, CLUSTERS_PER_PAGE, SAMPLE_FACES)
    expect(c.clusters.value.map((x) => x.id)).toEqual([uuid(3)])
  })
})
