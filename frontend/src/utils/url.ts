// The one place that builds URLs which carry a file path in the URL itself —
// raw bytes (`<img>`, `<video>`, downloads), the browsable index and public
// share links (ADR 0016). JSON calls never build URLs by hand: they go through
// the typed client in `utils/api.ts`, which puts the path in `?path=`.
//
// Every path segment is encoded with `encodeURIComponent`, so names with `#`,
// `?`, `%` or spaces round-trip; the `/` separators stay literal.

/** Percent-encode each segment of a storage path; leading/trailing and duplicate slashes are dropped. */
export function encodePath(path: string): string {
  return path
    .split('/')
    .filter((segment) => segment !== '')
    .map((segment) => encodeURIComponent(segment))
    .join('/')
}

/** Raw bytes of a file; `download` asks for `Content-Disposition: attachment`. */
export function rawUrl(storageId: number, path: string, opts: { download?: boolean } = {}): string {
  const url = `/api/storage/${storageId}/raw/${encodePath(path)}`
  return opts.download ? `${url}?download=1` : url
}

/** The browsable HTML index of a directory (trailing slash: its links are relative). */
export function indexUrl(storageId: number, path = ''): string {
  const encoded = encodePath(path)
  return `/api/storage/${storageId}/index/${encoded ? `${encoded}/` : ''}`
}

/** A stored thumbnail of content `hexHash` (`small`, `large` or `mini`). */
export function thumbnailUrl(hexHash: string, size: string): string {
  return `/api/storage/thumbnail/${encodeURIComponent(hexHash)}/${encodeURIComponent(size)}`
}

/** The public link of a share token: the server-rendered index, or the file's bytes. */
export function publicShareUrl(token: string, origin: string = window.location.origin): string {
  return `${origin}/s/${encodeURIComponent(token)}/`
}
