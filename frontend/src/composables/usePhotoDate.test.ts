import { describe, it, expect, vi, beforeEach } from 'vitest'
import { nextTick, reactive } from 'vue'
import { usePhotoDate } from './usePhotoDate'

const route = reactive<{ name: string; params: Record<string, string>; query: Record<string, string> }>({
  name: 'photos',
  params: {},
  query: {},
})
const replace = vi.fn()

vi.mock('vue-router', () => ({
  useRoute: () => route,
  useRouter: () => ({ replace }),
}))

describe('usePhotoDate', () => {
  beforeEach(() => {
    route.name = 'photos'
    route.params = {}
    route.query = {}
    replace.mockReset()
  })

  it('opens the current month without route params', () => {
    const now = new Date()
    const { year, month, day } = usePhotoDate()
    expect([year.value, month.value, day.value]).toEqual([now.getFullYear(), now.getMonth() + 1, null])
  })

  it('reads the route params, ignoring junk', () => {
    route.params = { year: '2023', month: 'x' }
    const { year, month, label } = usePhotoDate()
    expect([year.value, month.value]).toEqual([2023, null])
    expect(label.value).toBe('2023')
  })

  it('select drops parts below an unset one and updates the route', () => {
    route.params = { year: '2023' }
    const d = usePhotoDate()
    d.select(2024, 3, 7)
    expect(replace).toHaveBeenLastCalledWith({ name: 'photos', params: { year: '2024', month: '3', day: '7' }, query: {} })
    expect(d.label.value).toBe('March 7, 2024')
    d.select(2024, null, 7)
    expect(d.day.value).toBeNull()
    d.select(null, 3)
    expect([d.year.value, d.month.value]).toEqual([null, null])
    expect(d.label.value).toBe('All Photos')
    expect(replace).toHaveBeenLastCalledWith({ name: 'photos', params: {}, query: {} })
  })

  it('keeps the filter query when selecting a date', () => {
    route.query = { keyword: 'beach' }
    usePhotoDate().select(2024)
    expect(replace).toHaveBeenLastCalledWith({ name: 'photos', params: { year: '2024' }, query: { keyword: 'beach' } })
  })

  it('keeps the default month when only the query changes', async () => {
    const now = new Date()
    const d = usePhotoDate()
    // The router hands out a fresh (equal) params object on every navigation
    route.params = {}
    route.query = { color: 'blue' }
    await nextTick()
    expect([d.year.value, d.month.value]).toEqual([now.getFullYear(), now.getMonth() + 1])
  })

  it('follows back/forward navigation on the photos route only', async () => {
    route.params = { year: '2023' }
    const d = usePhotoDate()
    route.params = { year: '2022', month: '5' }
    await nextTick()
    expect([d.year.value, d.month.value]).toEqual([2022, 5])
    route.name = 'files'
    route.params = { year: '1999' }
    await nextTick()
    expect(d.year.value).toBe(2022)
  })
})
