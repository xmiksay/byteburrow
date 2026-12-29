// State of the FTP drops page (ADR 0018): the caller's drops, the storages a
// drop can target, the create form and the one-time password of the drop just
// created. The server is the authority on names and folders; the client checks
// only the name's shape so a typo is caught before the request.
import { ref, computed } from 'vue'
import { ftpDropService } from '../services/ftpDrop'
import { storageService } from '../services/storage'
import { errorMessage } from '../utils/errors'
import type { CreatedFtpDrop, FtpDrop, Storage } from '../api'

/** Twin of `ftp::credential::validate_name`: the name is the FTP username. */
const NAME_RE = /^[a-z0-9][a-z0-9._-]{0,31}$/

/** Trimmed and lowercased as the server stores it. */
export const normalizeDropName = (raw: string) => raw.trim().toLowerCase()

export const isValidDropName = (raw: string) => NAME_RE.test(normalizeDropName(raw))

/** A drop folder as shown to the user: `""` is the storage root. */
export const folderLabel = (folder: string) => `/${folder}`

export function useFtpDrops() {
  const drops = ref<FtpDrop[]>([])
  const storages = ref<Storage[]>([])
  const loading = ref(false)
  const error = ref<string | null>(null)

  const name = ref('')
  const storageId = ref('')
  const folder = ref('')
  const creating = ref(false)
  const created = ref<CreatedFtpDrop | null>(null)

  const nameInvalid = computed(() => name.value.trim() !== '' && !isValidDropName(name.value))
  const canCreate = computed(
    () => !creating.value && isValidDropName(name.value) && storageId.value !== '',
  )

  const fetchDrops = async () => {
    drops.value = await ftpDropService.list()
  }

  const load = async () => {
    try {
      loading.value = true
      error.value = null
      const [list, accessible] = await Promise.all([
        ftpDropService.list(),
        storageService.getStorages(),
      ])
      drops.value = list
      storages.value = accessible
      if (!storageId.value && accessible.length === 1) storageId.value = accessible[0].id
    } catch (err: unknown) {
      error.value = 'Failed to load FTP drops: ' + errorMessage(err)
    } finally {
      loading.value = false
    }
  }

  const create = async () => {
    if (!canCreate.value) return
    try {
      creating.value = true
      error.value = null
      created.value = await ftpDropService.create({
        name: normalizeDropName(name.value),
        storage_id: storageId.value,
        folder: folder.value.trim(),
      })
      name.value = ''
      folder.value = ''
      await fetchDrops()
    } catch (err: unknown) {
      error.value = 'Failed to create FTP drop: ' + errorMessage(err)
    } finally {
      creating.value = false
    }
  }

  /** The caller confirms first; revoking stops the device at its next command. */
  const revoke = async (drop: FtpDrop) => {
    try {
      error.value = null
      await ftpDropService.revoke(drop.id)
      if (created.value?.id === drop.id) created.value = null
      await fetchDrops()
    } catch (err: unknown) {
      error.value = 'Failed to revoke: ' + errorMessage(err)
    }
  }

  return {
    drops,
    storages,
    loading,
    error,
    name,
    storageId,
    folder,
    creating,
    created,
    nameInvalid,
    canCreate,
    load,
    create,
    revoke,
  }
}
