import { client, unwrap } from '../utils/api'
import type {
  AssignFaceRequest,
  Contact,
  CreateContactRequest,
  FaceCluster,
  FaceRef,
  NameClusterResponse,
  Page,
  RenameContactRequest,
} from '../api'

/** Filters for `GET /api/face/refs`; `undefined` leaves a filter off. */
export interface FaceRefFilters {
  contact_id?: string
  confirmed?: boolean
  unassigned?: boolean
  cluster_id?: string
}

export const faceService = {
  getContacts(): Promise<Contact[]> {
    return unwrap(client.GET('/api/face/contacts'))
  },

  createContact(body: CreateContactRequest): Promise<Contact> {
    return unwrap(client.POST('/api/face/contacts', { body }))
  },

  renameContact(id: string, body: RenameContactRequest): Promise<Contact> {
    return unwrap(client.PUT('/api/face/contacts/{id}', { params: { path: { id } }, body }))
  },

  deleteContact(id: string): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/face/contacts/{id}', { params: { path: { id } } }))
  },

  getRefs(filters: FaceRefFilters = {}, page = 1, perPage = 50): Promise<Page<FaceRef>> {
    return unwrap(
      client.GET('/api/face/refs', {
        params: { query: { page, per_page: perPage, ...filters } },
      }),
    )
  },

  assignFace(id: string, body: AssignFaceRequest): Promise<FaceRef> {
    return unwrap(client.PUT('/api/face/refs/{id}/assignment', { params: { path: { id } }, body }))
  },

  confirmFace(id: string, contactId?: string): Promise<{ message: string }> {
    // `contact_id` overrides any existing assignment in the same call; send it
    // only when the caller explicitly asked for one (null would clear the label).
    const body = contactId !== undefined ? { contact_id: contactId } : {}
    return unwrap(client.POST('/api/face/refs/{id}/confirm', { params: { path: { id } }, body }))
  },

  withdrawFace(id: string): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/face/refs/{id}/confirm', { params: { path: { id } } }))
  },

  /** Clusters of unknown faces, largest first, with up to `sample` faces each. */
  getClusters(page = 1, perPage = 50, sample = 6): Promise<Page<FaceCluster>> {
    return unwrap(
      client.GET('/api/face/clusters', { params: { query: { page, per_page: perPage, sample } } }),
    )
  },

  /** Confirm every face of a cluster (that the caller may change) as `contactId`. */
  nameCluster(id: string, contactId: string, revision: string): Promise<NameClusterResponse> {
    return unwrap(
      client.POST('/api/face/clusters/{id}/name', {
        params: { path: { id } },
        body: { contact_id: contactId, revision },
      }),
    )
  },

  /** "Not this person": pin the face without a contact, out of the cluster. */
  removeFromCluster(id: string, faceId: string): Promise<FaceRef> {
    return unwrap(
      client.DELETE('/api/face/clusters/{id}/faces/{face_id}', {
        params: { path: { id, face_id: faceId } },
      }),
    )
  },

  /** Queue a re-clustering (admin); it runs in the background (202 Accepted). */
  refreshClusters(): Promise<{ message: string }> {
    return unwrap(client.POST('/api/face/clusters/refresh'))
  },

  /** Queue a full re-match; it runs in the background (202 Accepted). */
  rematch(): Promise<{ message: string }> {
    return unwrap(client.POST('/api/face/rematch'))
  },
}
