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

const roots = [{ id: 1 }, { id: 2 }]

describe('useRoutedDirectory', () => {
  beforeEach(() => {
    route.name = 'files'
    route.params = {}
    push.mockReset()
    replace.mockReset()
  })

  it('selects the root and path named in the URL', () => {
    route.params = { storageId: '2', path: 'a/b' }
    const onChange = vi.fn()
    const dir = useRoutedDirectory('files', 'storageId', onChange)
    dir.setRoots(roots)
    expect(dir.selected.value).toEqual({ id: 2 })
    expect(dir.currentPath.value).toBe('a/b')
    expect(dir.pathSegments.value).toEqual(['a', 'b'])
    expect(onChange).toHaveBeenCalledOnce()
    expect(replace).not.toHaveBeenCalled()
  })

  it('redirects to the first root when the URL names none', () => {
    const onChange = vi.fn()
    const dir = useRoutedDirectory('files', 'storageId', onChange)
    dir.setRoots(roots)
    expect(replace).toHaveBeenCalledWith({ name: 'files', params: { storageId: 1, path: '' } })
    expect(onChange).not.toHaveBeenCalled()
  })

  it('navigates within the selected root and up to its parent', () => {
    route.params = { storageId: '1', path: 'a/b' }
    const dir = useRoutedDirectory('files', 'storageId', vi.fn())
    dir.setRoots(roots)
    dir.navigateUp()
    expect(push).toHaveBeenLastCalledWith({ name: 'files', params: { storageId: 1, path: 'a' } })
    dir.navigateTo('x')
    expect(push).toHaveBeenLastCalledWith({ name: 'files', params: { storageId: 1, path: 'x' } })
    dir.selectRoot(2)
    expect(push).toHaveBeenLastCalledWith({ name: 'files', params: { storageId: 2, path: '' } })
    dir.selectRoot(99)
    expect(push).toHaveBeenCalledTimes(3)
  })

  it('follows route changes and ignores other routes', async () => {
    route.params = { storageId: '1', path: '' }
    const onChange = vi.fn()
    const dir = useRoutedDirectory('files', 'storageId', onChange)
    dir.setRoots(roots)

    route.params = { storageId: '1', path: 'docs' }
    await nextTick()
    expect(dir.currentPath.value).toBe('docs')

    route.params = { storageId: '2', path: '' }
    await nextTick()
    expect(dir.selected.value).toEqual({ id: 2 })
    expect(dir.currentPath.value).toBe('')

    route.name = 'photos'
    route.params = { storageId: '1', path: 'elsewhere' }
    await nextTick()
    expect(dir.selected.value).toEqual({ id: 2 })
    expect(onChange).toHaveBeenCalledTimes(3)
  })
})
