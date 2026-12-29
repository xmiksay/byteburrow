import { describe, it, expect, vi, beforeEach } from 'vitest'
import { nextTick, reactive } from 'vue'
import { photoFilterQuery, usePhotoFilter } from './usePhotoFilter'

const route = reactive<{ name: string; params: Record<string, string>; query: Record<string, unknown> }>({
  name: 'photos',
  params: {},
  query: {},
})
const replace = vi.fn()

vi.mock('vue-router', () => ({
  useRoute: () => route,
  useRouter: () => ({ replace }),
}))

describe('photoFilterQuery', () => {
  it('trims the keyword and leaves blanks out', () => {
    expect(photoFilterQuery('  beach ', '')).toEqual({ keyword: 'beach' })
    expect(photoFilterQuery('   ', '')).toEqual({})
  })

  it('keeps palette colours only', () => {
    expect(photoFilterQuery('', 'sky blue')).toEqual({ color: 'sky blue' })
    expect(photoFilterQuery('', 'Blue')).toEqual({})
    expect(photoFilterQuery('', 'chartreuse')).toEqual({})
  })
})

describe('usePhotoFilter', () => {
  beforeEach(() => {
    route.name = 'photos'
    route.params = { year: '2024' }
    route.query = {}
    replace.mockReset()
  })

  it('reads the filter from the route query, ignoring junk', () => {
    route.query = { keyword: 'dog', color: 'not-a-colour' }
    const f = usePhotoFilter()
    expect(f.keyword.value).toBe('dog')
    expect(f.filter.value).toEqual({ keyword: 'dog' })
    expect(f.active.value).toBe(true)
  })

  it('ignores repeated query values', () => {
    route.query = { keyword: ['a', 'b'] }
    const f = usePhotoFilter()
    expect(f.filter.value).toEqual({})
    expect(f.active.value).toBe(false)
  })

  it('apply writes the selection to the query, keeping other keys', () => {
    route.query = { keyword: 'old', other: 'x' }
    const f = usePhotoFilter()
    f.keyword.value = '  cat '
    f.apply()
    expect(replace).toHaveBeenLastCalledWith({ query: { other: 'x', keyword: 'cat' } })
    f.keyword.value = ''
    f.apply()
    expect(replace).toHaveBeenLastCalledWith({ query: { other: 'x' } })
  })

  it('toggleColor selects a colour and clears it on a second pick', () => {
    const f = usePhotoFilter()
    f.toggleColor('blue')
    expect(f.color.value).toBe('blue')
    expect(replace).toHaveBeenLastCalledWith({ query: { color: 'blue' } })
    f.toggleColor('red')
    expect(replace).toHaveBeenLastCalledWith({ query: { color: 'red' } })
    f.toggleColor('red')
    expect(f.color.value).toBe('')
    expect(replace).toHaveBeenLastCalledWith({ query: {} })
  })

  it('clear drops both', () => {
    route.query = { keyword: 'cat', color: 'blue' }
    const f = usePhotoFilter()
    f.clear()
    expect([f.keyword.value, f.color.value]).toEqual(['', ''])
    expect(replace).toHaveBeenLastCalledWith({ query: {} })
  })

  it('follows back/forward navigation on the photos route only', async () => {
    const f = usePhotoFilter()
    route.query = { keyword: 'sea', color: 'navy' }
    await nextTick()
    expect([f.keyword.value, f.color.value]).toEqual(['sea', 'navy'])
    route.name = 'files'
    route.query = { keyword: 'other' }
    await nextTick()
    expect(f.keyword.value).toBe('sea')
  })

  it('keeps the typed spacing while the route holds the same keyword', async () => {
    const f = usePhotoFilter()
    f.keyword.value = 'sea '
    route.query = { keyword: 'sea' }
    await nextTick()
    expect(f.keyword.value).toBe('sea ')
  })
})
