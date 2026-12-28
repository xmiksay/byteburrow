import { describe, it, expect } from 'vitest'
import { useEditDialog } from './useEditDialog'

const blank = () => ({ name: '', admin: false })

describe('useEditDialog', () => {
  it('opens blank for create and with the record for edit', () => {
    const d = useEditDialog(blank)
    d.openCreate()
    expect(d.open.value).toBe(true)
    expect(d.editingId.value).toBeNull()
    expect(d.form.value).toEqual(blank())

    d.openEdit(7, { name: 'alice', admin: true })
    expect(d.editingId.value).toBe(7)
    expect(d.form.value).toEqual({ name: 'alice', admin: true })
  })

  it('collects the failed checks and clears them on reopen', () => {
    const d = useEditDialog(blank)
    d.openCreate()
    const valid = d.validate([
      ['name', false, 'Name is required'],
      ['admin', true, 'unused'],
    ])
    expect(valid).toBe(false)
    expect(d.errors.value).toEqual({ name: 'Name is required' })

    d.openCreate()
    expect(d.errors.value).toEqual({})
    expect(d.validate([['name', true, 'x']])).toBe(true)
  })

  it('close resets the edited record and errors', () => {
    const d = useEditDialog(blank)
    d.openEdit(3, { name: 'x', admin: false })
    d.validate([['name', false, 'bad']])
    d.close()
    expect(d.open.value).toBe(false)
    expect(d.editingId.value).toBeNull()
    expect(d.errors.value).toEqual({})
  })
})
