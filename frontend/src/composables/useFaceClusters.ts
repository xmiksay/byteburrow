// State of the "Who is this?" screen: one page of unknown-face clusters and the
// decisions on them. Decided clusters leave the list at once; the server
// re-matches and re-clusters in the background (ADR 0020). Naming sends the
// cluster's listed `revision`: a cluster that changed since is refused (409),
// so the page is reloaded after a failed naming and after a removal.
import { ref } from 'vue'
import { faceService } from '../services/face'
import { errorMessage } from '../utils/errors'
import type { Contact, FaceCluster } from '../api'

export const CLUSTERS_PER_PAGE = 24
export const SAMPLE_FACES = 8

/** Naming a cluster as a new contact failed after the contact was created. */
export class ContactKeptError extends Error {
  readonly contact: Contact

  constructor(contact: Contact, cause: unknown) {
    super(
      `Created the contact "${contact.name}", but the group could not be named — it changed ` +
        `since it was shown, or you may not change its faces (${errorMessage(cause)}). ` +
        `Pick "${contact.name}" for it in the reloaded list.`,
    )
    this.name = 'ContactKeptError'
    this.contact = contact
  }
}

export function useFaceClusters() {
  const clusters = ref<FaceCluster[]>([])
  const page = ref(1)
  const totalPages = ref(1)
  const total = ref(0)
  const loading = ref(false)
  const error = ref<string | null>(null)
  /** The cluster an action is running on. */
  const busyId = ref<string | null>(null)

  const load = async (to = page.value) => {
    try {
      loading.value = true
      error.value = null
      const result = await faceService.getClusters(to, CLUSTERS_PER_PAGE, SAMPLE_FACES)
      clusters.value = result.items
      page.value = result.page
      totalPages.value = Math.max(1, result.total_pages)
      total.value = result.total
    } catch (err: unknown) {
      error.value = 'Failed to load clusters: ' + errorMessage(err)
    } finally {
      loading.value = false
    }
  }

  const drop = (id: string) => {
    clusters.value = clusters.value.filter((c) => c.id !== id)
    total.value = Math.max(0, total.value - 1)
  }

  // The rest of the page slid up a page boundary: refetch once it ran dry.
  const refillIfEmpty = async () => {
    if (clusters.value.length === 0 && total.value > 0) {
      await load(Math.min(page.value, Math.ceil(total.value / CLUSTERS_PER_PAGE)))
    }
  }

  const busy = async <T>(id: string, action: () => Promise<T>): Promise<T> => {
    busyId.value = id
    try {
      return await action()
    } finally {
      busyId.value = null
    }
  }

  // Name the cluster as `contactId`; on failure (it may have changed since it
  // was listed) the page is reloaded before the error goes on.
  const confirmAs = async (cluster: FaceCluster, contactId: string) => {
    try {
      const { named } = await faceService.nameCluster(cluster.id, contactId, cluster.revision)
      drop(cluster.id)
      await refillIfEmpty()
      return named
    } catch (err: unknown) {
      await load()
      throw err
    }
  }

  /** Confirm the cluster's faces as `contactId`; returns how many were named. */
  const name = (cluster: FaceCluster, contactId: string) =>
    busy(cluster.id, () => confirmAs(cluster, contactId))

  /**
   * Create a contact called `contactName` and name the cluster after it. The
   * contact stays when naming then fails (the cluster changed, or no face of it
   * may be changed): a {@link ContactKeptError} says so.
   */
  const nameAsNew = (cluster: FaceCluster, contactName: string) =>
    busy(cluster.id, async (): Promise<Contact> => {
      const contact = await faceService.createContact({ name: contactName.trim() })
      try {
        await confirmAs(cluster, contact.id)
      } catch (err: unknown) {
        throw new ContactKeptError(contact, err)
      }
      return contact
    })

  /**
   * Take one face out of the cluster ("not this person"). A single face left
   * is no group: it leaves the list (the server dissolves it on its next
   * clustering); otherwise the page is reloaded for the new revision.
   */
  const removeFace = (cluster: FaceCluster, faceId: string) =>
    busy(cluster.id, async () => {
      await faceService.removeFromCluster(cluster.id, faceId)
      if (cluster.size - 1 < 2) {
        drop(cluster.id)
        await refillIfEmpty()
      } else {
        await load()
      }
    })

  return { clusters, page, totalPages, total, loading, error, busyId, load, name, nameAsNew, removeFace }
}
