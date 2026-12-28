import { ref, type Ref } from 'vue'

/**
 * State of a create/edit form dialog: which record is edited (none when
 * creating), the form values and their validation errors.
 */
export function useEditDialog<F extends object>(blank: () => F) {
  const open = ref(false)
  const editingId = ref<number | null>(null)
  const form = ref(blank()) as Ref<F>
  const errors = ref<Record<string, string>>({})
  const submitting = ref(false)

  const show = (id: number | null, values: F) => {
    editingId.value = id
    form.value = values
    errors.value = {}
    open.value = true
  }

  const openCreate = (values: F = blank()) => show(null, values)
  const openEdit = (id: number, values: F) => show(id, values)

  const close = () => {
    open.value = false
    editingId.value = null
    errors.value = {}
  }

  /** Record `message` for `field` when `ok` is false; true when the form is valid. */
  const validate = (checks: Array<[field: string, ok: boolean, message: string]>) => {
    errors.value = {}
    for (const [field, ok, message] of checks) {
      if (!ok) errors.value[field] = message
    }
    return Object.keys(errors.value).length === 0
  }

  return { open, editingId, form, errors, submitting, openCreate, openEdit, close, validate }
}
