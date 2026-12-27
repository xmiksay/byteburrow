import { client, unwrap } from '../utils/api'
import type {
  AssignFaceRequest,
  Contact,
  CreateContactRequest,
  FaceRef,
  Page,
  RenameContactRequest,
} from '../api'

/** Filters for `GET /api/face/refs`; `undefined` leaves a filter off. */
export interface FaceRefFilters {
  contact_id?: number
  confirmed?: boolean
  unassigned?: boolean
}

export const faceService = {
  getContacts(): Promise<Contact[]> {
    return unwrap(client.GET('/api/face/contacts'))
  },

  createContact(body: CreateContactRequest): Promise<Contact> {
    return unwrap(client.POST('/api/face/contacts', { body }))
  },

  renameContact(id: number, body: RenameContactRequest): Promise<Contact> {
    return unwrap(client.PUT('/api/face/contacts/{id}', { params: { path: { id } }, body }))
  },

  deleteContact(id: number): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/face/contacts/{id}', { params: { path: { id } } }))
  },

  getRefs(filters: FaceRefFilters = {}, page = 1, perPage = 50): Promise<Page<FaceRef>> {
    return unwrap(
      client.GET('/api/face/refs', {
        params: { query: { page, per_page: perPage, ...filters } },
      }),
    )
  },

  assignFace(id: number, body: AssignFaceRequest): Promise<FaceRef> {
    return unwrap(client.PUT('/api/face/refs/{id}/assignment', { params: { path: { id } }, body }))
  },

  confirmFace(id: number, contactId?: number): Promise<{ message: string }> {
    // `contact_id` overrides any existing assignment in the same call; send it
    // only when the caller explicitly asked for one (null would clear the label).
    const body = contactId !== undefined ? { contact_id: contactId } : {}
    return unwrap(client.POST('/api/face/refs/{id}/confirm', { params: { path: { id } }, body }))
  },

  withdrawFace(id: number): Promise<{ message: string }> {
    return unwrap(client.DELETE('/api/face/refs/{id}/confirm', { params: { path: { id } } }))
  },

  /** Queue a full re-match; it runs in the background (202 Accepted). */
  rematch(): Promise<{ message: string }> {
    return unwrap(client.POST('/api/face/rematch'))
  },
}
