// Typed JSON client: `openapi-fetch` over the generated `schema.d.ts`, so every
// JSON URL, parameter and body is checked against the server's OpenAPI spec —
// components never build JSON URLs by hand. Paths travel in `?path=` (encoded
// once by the client). URLs with a path in the URL itself (raw bytes, index,
// public links) come from `utils/url.ts`.
import createClient from 'openapi-fetch'
import type { components, Page, paths } from '../api'

/** Error envelope returned by the API (`ErrorResponse` in the OpenAPI spec). */
export type ApiError = components['schemas']['ErrorResponse']

export type { Page }

export const client = createClient<paths>({
  // Absolute, so `Request` also works outside a browser document (tests).
  baseUrl: typeof window !== 'undefined' ? window.location.origin : '',
  credentials: 'same-origin',
  // Resolved per call, so a stubbed `fetch` (tests) is picked up.
  fetch: (request: Request) => globalThis.fetch(request),
})

interface FetchResult<T> {
  data?: T
  error?: unknown
  response: Response
}

/** The response data of an openapi-fetch call, or an `Error` with the API's message. */
export async function unwrap<T>(call: Promise<FetchResult<T>>): Promise<NonNullable<T>> {
  const { data, error, response } = await call
  if (error !== undefined || !response.ok) {
    const message = (error as Partial<ApiError> | undefined)?.error
    throw new Error(message || `Request failed with status ${response.status}`)
  }
  return data as NonNullable<T>
}

/**
 * Walk every page of a paginated list endpoint and return the flattened
 * items, so callers keep a plain `T[]` view while the API is paginated.
 */
export async function getAllPages<T>(
  fetchPage: (page: number, perPage: number) => Promise<Page<T>>,
  perPage = 200,
): Promise<T[]> {
  const first = await fetchPage(1, perPage)
  const items = [...first.items]
  for (let page = 2; page <= first.total_pages; page++) {
    items.push(...(await fetchPage(page, perPage)).items)
  }
  return items
}

/** Throw the API's error message for a failed raw (non-JSON) request. */
export async function ensureOk(response: Response): Promise<Response> {
  if (!response.ok) {
    const body: Partial<ApiError> = await response.json().catch(() => ({}))
    throw new Error(body.error || `Request failed with status ${response.status}`)
  }
  return response
}
