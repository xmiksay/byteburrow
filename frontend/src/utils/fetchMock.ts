// Test helpers for code that calls `fetch` (directly or via openapi-fetch,
// which passes a `Request`).

/** A JSON `Response` as the API returns it. */
export const jsonResponse = (body: unknown, ok = true, status = ok ? 200 : 400): Response =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })

/** What a mocked `fetch` was called with: path + query, method and JSON body. */
export async function fetchCall(
  call: unknown[],
): Promise<{ url: string; method: string; body: unknown }> {
  const request = call[0] as Request
  const url = new URL(request.url)
  const text = await request.text()
  return {
    url: `${url.pathname}${url.search}`,
    method: request.method,
    body: text ? JSON.parse(text) : undefined,
  }
}
