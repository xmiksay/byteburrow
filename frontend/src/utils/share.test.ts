import { describe, it, expect } from 'vitest'
import { shareStoragePath, shareRelativePath } from './share'

describe('shareStoragePath', () => {
  it('joins the share root and the relative path', () => {
    expect(shareStoragePath('docs', 'a/b.txt')).toBe('docs/a/b.txt')
  })

  it('is the root itself for the share root', () => {
    expect(shareStoragePath('docs', '')).toBe('docs')
  })

  it('is the relative path for a storage-root share', () => {
    expect(shareStoragePath('', 'a')).toBe('a')
  })
})

describe('shareRelativePath', () => {
  it('strips the share root', () => {
    expect(shareRelativePath('docs', 'docs/a/b.txt')).toBe('a/b.txt')
  })

  it('maps the root itself to the empty path', () => {
    expect(shareRelativePath('docs', 'docs')).toBe('')
  })

  it('does not strip a sibling sharing the prefix', () => {
    expect(shareRelativePath('docs', 'docs2/a')).toBe('docs2/a')
  })

  it('keeps paths of a storage-root share', () => {
    expect(shareRelativePath('', 'a/b')).toBe('a/b')
  })
})
