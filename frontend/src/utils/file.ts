import type { DirectoryEntry } from '../types'
import { thumbnailUrl } from './url'

/** Icon categories, one bundled icon each (`/icons/{category}.svg`, #119). */
export const FILE_CATEGORIES = [
    'image', 'video', 'audio', 'pdf', 'text', 'archive', 'document', 'model', 'file', 'folder',
] as const
export type FileCategory = (typeof FILE_CATEGORIES)[number]

export type ThumbnailSize = 'mini' | 'small' | 'large'

const ARCHIVES = ['zip', 'gzip', 'x-tar', 'x-bzip2', 'x-xz', 'x-7z-compressed', 'vnd.rar', 'zstd', 'x-zstd']
const DOCUMENTS = ['msword', 'vnd.ms-excel', 'vnd.ms-powerpoint', 'rtf']
const TEXT = ['json', 'xml', 'javascript', 'x-sh', 'toml', 'yaml', 'x-yaml', 'sql']

/**
 * The icon category of a file of `contentType` (or of a directory) — the twin
 * of `icons::category` in `src/web/icons.rs`; both tests read one case table,
 * `fileCategory.cases.json`.
 */
export const fileCategory = (contentType: string | null | undefined, isDir = false): FileCategory => {
    if (isDir) return 'folder'
    if (!contentType) return 'file'
    const slash = contentType.indexOf('/')
    const kind = slash < 0 ? contentType : contentType.slice(0, slash)
    const sub = slash < 0 ? '' : contentType.slice(slash + 1)
    if (kind === 'image' || kind === 'video' || kind === 'audio' || kind === 'text') return kind
    // 3D models (#124: STL; `model/*` is the IANA top-level type).
    if (kind === 'model') return 'model'
    if (sub === 'pdf') return 'pdf'
    if (ARCHIVES.includes(sub)) return 'archive'
    if (
        sub.startsWith('vnd.openxmlformats-officedocument') ||
        sub.startsWith('vnd.oasis.opendocument') ||
        DOCUMENTS.includes(sub)
    ) return 'document'
    if (TEXT.includes(sub) || sub.endsWith('+xml') || sub.endsWith('+json')) return 'text'
    return 'file'
}

/** The icon category of a listed entry. */
export const entryCategory = (entry: DirectoryEntry): FileCategory =>
    fileCategory(entry.content_type, entry.entry_type === 'Directory')

/**
 * The public thumbnail URL of content `hexHash`, or null when the listing says
 * no thumbnail is stored — so the SPA never requests one known to 404.
 */
export const thumbSrc = (
    hexHash: string | null | undefined,
    hasThumbnail: boolean | null | undefined,
    size: ThumbnailSize,
): string | null => (hexHash && hasThumbnail ? thumbnailUrl(hexHash, size) : null)

/**
 * Format file size in human-readable format
 */
export const formatSize = (bytes?: number | null): string => {
    if (bytes === undefined || bytes === null) return ''
    const units = ['B', 'KB', 'MB', 'GB', 'TB']
    let size = bytes
    let unitIdx = 0
    while (size >= 1024 && unitIdx < units.length - 1) {
        size /= 1024
        unitIdx++
    }
    return unitIdx === 0 ? `${bytes} B` : `${size.toFixed(0)} ${units[unitIdx]}`
}

/**
 * Format date in short locale format
 */
export const formatDate = (dateStr?: string): string => {
    if (!dateStr) return '-'
    const date = new Date(dateStr)
    return date.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: '2-digit' })
}

/**
 * Get basename of a path
 */
export const getBasename = (path: string): string => {
    return path.split('/').filter(s => s).pop() || path
}

/**
 * Check if file is viewable as text
 */
export const isViewableAsText = (path: string): boolean => {
    const ext = path.split('.').pop()?.toLowerCase()
    return [
        'txt', 'md', 'markdown', 'rs', 'js', 'mjs', 'ts', 'tsx', 'jsx', 'json',
        'css', 'html', 'htm', 'toml', 'yaml', 'yml', 'xml', 'csv', 'ini',
        'py', 'java', 'c', 'cpp', 'cc', 'cxx', 'h', 'hpp', 'go', 'sh', 'rb',
        'php', 'swift', 'kt', 'kts', 'vue', 'sql'
    ].includes(ext || '')
}

/**
 * Check if file is an image
 */
export const isImage = (path: string): boolean => {
    const ext = path.split('.').pop()?.toLowerCase() || ''
    return ['jpg', 'jpeg', 'png', 'gif', 'webp', 'bmp', 'svg'].includes(ext)
}

/**
 * Check if file is a video
 */
export const isVideo = (path: string): boolean => {
    const ext = path.split('.').pop()?.toLowerCase() || ''
    return ['mp4', 'webm', 'ogv', 'mov', 'mkv', 'avi', 'mpg', 'mpeg', 'wmv', 'flv'].includes(ext)
}

/**
 * Check if file is audio
 */
export const isAudio = (path: string): boolean => {
    const ext = path.split('.').pop()?.toLowerCase() || ''
    return ['mp3', 'wav', 'ogg', 'm4a', 'aac', 'flac'].includes(ext)
}

/**
 * Check if file is audio or video
 */
export const isMediaFile = (path: string): boolean => {
    return isImage(path) || isAudio(path) || isVideo(path)
}

/**
 * Thumbnail URL of an entry, or null when it has no stored thumbnail
 */
export const getThumbnailUrl = (entry: DirectoryEntry, size: ThumbnailSize): string | null => {
    if (!entry.hash || entry.hash.length === 0) return null
    const hex = Array.from(entry.hash).map(b => b.toString(16).padStart(2, '0')).join('')
    return thumbSrc(hex, entry.has_thumbnail, size)
}

/**
 * Sort entries with directories first
 */
export const sortEntries = (entries: DirectoryEntry[]): DirectoryEntry[] => {
    return [...entries].sort((a, b) => {
        if (a.entry_type === 'Directory' && b.entry_type !== 'Directory') return -1
        if (a.entry_type !== 'Directory' && b.entry_type === 'Directory') return 1
        return a.path.localeCompare(b.path)
    })
}
