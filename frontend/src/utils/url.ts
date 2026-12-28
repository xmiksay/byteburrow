// The one place that builds URLs which carry a file path in the URL itself —
// raw bytes (`<img>`, `<video>`, downloads) and public share links (ADR 0016).
// JSON calls never build URLs by hand: they go through the typed client in
// `utils/api.ts`, which puts the path in `?path=`.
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
export function rawUrl(storageId: string, path: string, opts: { download?: boolean } = {}): string {
  const url = `/api/storage/${storageId}/raw/${encodePath(path)}`
  return opts.download ? `${url}?download=1` : url
}

/** The public thumbnail of content `hexHash` (`small`, `large` or `mini`, #119). */
export function thumbnailUrl(hexHash: string, size: string): string {
  return `/thumbnail/${encodeURIComponent(hexHash)}/${encodeURIComponent(size)}`
}

/** The bundled file-type icon of `category` (#119). */
export function iconUrl(category: string): string {
  return `/icons/${encodeURIComponent(category)}.svg`
}

/** The public link of a share token: the server-rendered index, or the file's bytes. */
export function publicShareUrl(token: string, origin: string = window.location.origin): string {
  return `${origin}/s/${encodeURIComponent(token)}/`
}
