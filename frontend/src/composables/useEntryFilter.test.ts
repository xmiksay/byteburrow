import { describe, it, expect } from 'vitest'
import { ref } from 'vue'
import { useEntryFilter } from './useEntryFilter'
import type { DirectoryEntry } from '../types'

const entry = (path: string, entry_type: DirectoryEntry['entry_type'], tags: number[] = []): DirectoryEntry => ({
  path,
  entry_type,
  size: 0,
  modified_at: '2024-01-01T00:00:00Z',
  created_at: '2024-01-01T00:00:00Z',
  notify: false,
  tags,
})

const listing = () => ref([
  entry('dir/b.txt', 'File', [1]),
  entry('dir/Alpha.txt', 'File', [1, 2]),
  entry('dir/sub', 'Directory'),
])

const paths = (es: DirectoryEntry[]) => es.map(e => e.path)

describe('useEntryFilter', () => {
  it('shows every entry, sorted, with no filter', () => {
    const { visibleEntries } = useEntryFilter(listing())
    expect(paths(visibleEntries.value)).toEqual(['dir/sub', 'dir/Alpha.txt', 'dir/b.txt'])
  })

  it('matches the basename case-insensitively, ignoring surrounding spaces', () => {
    const { filterName, visibleEntries } = useEntryFilter(listing())
    filterName.value = '  ALP '
    expect(paths(visibleEntries.value)).toEqual(['dir/Alpha.txt'])
  })

  it('does not match on the parent directory', () => {
    const { filterName, visibleEntries } = useEntryFilter(listing())
    filterName.value = 'dir'
    expect(visibleEntries.value).toEqual([])
  })

  it('requires every toggled tag, and toggling again removes it', () => {
    const { toggleFilterTag, filterTags, visibleEntries } = useEntryFilter(listing())
    toggleFilterTag(1)
    expect(paths(visibleEntries.value)).toEqual(['dir/Alpha.txt', 'dir/b.txt'])
    toggleFilterTag(2)
    expect(paths(visibleEntries.value)).toEqual(['dir/Alpha.txt'])
    toggleFilterTag(2)
    toggleFilterTag(1)
    expect(filterTags.value).toEqual([])
    expect(visibleEntries.value).toHaveLength(3)
  })
})
