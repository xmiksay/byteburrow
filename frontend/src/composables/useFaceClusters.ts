// State of the "Who is this?" screen: one page of unknown-face clusters and the
// decisions on them. Decided clusters leave the list at once; the server
// re-matches and re-clusters in the background (ADR 0020).
import { ref } from 'vue'
import { faceService } from '../services/face'
import { errorMessage } from '../utils/errors'
import type { Contact, FaceCluster } from '../api'

export const CLUSTERS_PER_PAGE = 24
export const SAMPLE_FACES = 8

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

  /** Confirm the cluster's faces as `contactId`; returns how many were named. */
  const name = (cluster: FaceCluster, contactId: string) =>
    busy(cluster.id, async () => {
      const { named } = await faceService.nameCluster(cluster.id, contactId)
      drop(cluster.id)
      await refillIfEmpty()
      return named
    })

  /** Create a contact called `contactName` and name the cluster after it. */
  const nameAsNew = (cluster: FaceCluster, contactName: string) =>
    busy(cluster.id, async (): Promise<Contact> => {
      const contact = await faceService.createContact({ name: contactName.trim() })
      await faceService.nameCluster(cluster.id, contact.id)
      drop(cluster.id)
      await refillIfEmpty()
      return contact
    })

  /** Take one face out of the cluster ("not this person"). */
  const removeFace = (cluster: FaceCluster, faceId: string) =>
    busy(cluster.id, async () => {
      await faceService.removeFromCluster(cluster.id, faceId)
      const faces = cluster.faces.filter((f) => f.id !== faceId)
      const size = cluster.size - 1
      if (size <= 0) {
        drop(cluster.id)
        await refillIfEmpty()
      } else if (faces.length === 0) {
        await load()
      } else {
        clusters.value = clusters.value.map((c) => (c.id === cluster.id ? { ...c, faces, size } : c))
      }
    })

  return { clusters, page, totalPages, total, loading, error, busyId, load, name, nameAsNew, removeFace }
}
