import { describe, it, expect, vi, beforeEach } from 'vitest'
import { nextTick, reactive } from 'vue'
import { useRoutedDirectory } from './useRoutedDirectory'

const route = reactive<{ name: string; params: Record<string, string> }>({ name: 'files', params: {} })
const push = vi.fn()
const replace = vi.fn()

vi.mock('vue-router', () => ({
  useRoute: () => route,
  useRouter: () => ({ push, replace }),
}))

// UUIDs that start with digits: a numeric parse of the route param would mangle them.
const A = '0193f6a0-7c1e-7d2a-9b3c-000000000001'
const B = '0193f6a0-7c1e-7d2a-9b3c-000000000002'
const roots = [{ id: A }, { id: B }]

describe('useRoutedDirectory', () => {
  beforeEach(() => {
    route.name = 'files'
    route.params = {}
    push.mockReset()
    replace.mockReset()
  })

  it('selects the root and path named in the URL', () => {
    route.params = { storageId: B, path: 'a/b' }
    const onChange = vi.fn()
    const dir = useRoutedDirectory('files', 'storageId', onChange)
    dir.setRoots(roots)
    expect(dir.selected.value).toEqual({ id: B })
    expect(dir.currentPath.value).toBe('a/b')
    expect(dir.pathSegments.value).toEqual(['a', 'b'])
    expect(onChange).toHaveBeenCalledOnce()
    expect(replace).not.toHaveBeenCalled()
  })

  it('matches an uppercase id in the URL to the lowercase API id', async () => {
    route.params = { storageId: B.toUpperCase(), path: '' }
    const dir = useRoutedDirectory('files', 'storageId', vi.fn())
    dir.setRoots(roots)
    expect(dir.selected.value).toEqual({ id: B })
    expect(replace).not.toHaveBeenCalled()

    route.params = { storageId: A.toUpperCase(), path: '' }
    await nextTick()
    expect(dir.selected.value).toEqual({ id: A })
  })

  it('redirects to the first root when the URL names none', () => {
    const onChange = vi.fn()
    const dir = useRoutedDirectory('files', 'storageId', onChange)
    dir.setRoots(roots)
    expect(replace).toHaveBeenCalledWith({ name: 'files', params: { storageId: A, path: '' } })
    expect(onChange).not.toHaveBeenCalled()
  })

  it('navigates within the selected root and up to its parent', () => {
    route.params = { storageId: A, path: 'a/b' }
    const dir = useRoutedDirectory('files', 'storageId', vi.fn())
    dir.setRoots(roots)
    dir.navigateUp()
    expect(push).toHaveBeenLastCalledWith({ name: 'files', params: { storageId: A, path: 'a' } })
    dir.navigateTo('x')
    expect(push).toHaveBeenLastCalledWith({ name: 'files', params: { storageId: A, path: 'x' } })
    dir.selectRoot(B)
    expect(push).toHaveBeenLastCalledWith({ name: 'files', params: { storageId: B, path: '' } })
    dir.selectRoot('0193f6a0-7c1e-7d2a-9b3c-000000000009')
    expect(push).toHaveBeenCalledTimes(3)
  })

  it('follows route changes and ignores other routes', async () => {
    route.params = { storageId: A, path: '' }
    const onChange = vi.fn()
    const dir = useRoutedDirectory('files', 'storageId', onChange)
    dir.setRoots(roots)

    route.params = { storageId: A, path: 'docs' }
    await nextTick()
    expect(dir.currentPath.value).toBe('docs')

    route.params = { storageId: B, path: '' }
    await nextTick()
    expect(dir.selected.value).toEqual({ id: B })
    expect(dir.currentPath.value).toBe('')

    route.name = 'photos'
    route.params = { storageId: A, path: 'elsewhere' }
    await nextTick()
    expect(dir.selected.value).toEqual({ id: B })
    expect(onChange).toHaveBeenCalledTimes(3)
  })
})
