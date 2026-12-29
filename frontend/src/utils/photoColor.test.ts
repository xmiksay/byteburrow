import { describe, it, expect } from 'vitest'
import { PHOTO_PALETTE, formatShare, isPaletteColor, paletteHex } from './photoColor'

describe('photoColor', () => {
  it('has the worker palette: 29 distinct names with CSS hex colours', () => {
    expect(PHOTO_PALETTE).toHaveLength(29)
    expect(new Set(PHOTO_PALETTE.map(([n]) => n)).size).toBe(29)
    for (const [, hex] of PHOTO_PALETTE) expect(hex).toMatch(/^#[0-9a-f]{6}$/)
  })

  it('knows palette names only', () => {
    expect(isPaletteColor('sky blue')).toBe(true)
    expect(isPaletteColor('Sky Blue')).toBe(false)
    expect(isPaletteColor('')).toBe(false)
  })

  it('maps names to hex, unknown names to gray', () => {
    expect(paletteHex('crimson')).toBe('#dc143c')
    expect(paletteHex('chartreuse')).toBe('#808080')
  })

  it('formats shares as whole percentages', () => {
    expect(formatShare(0.416)).toBe('42%')
    expect(formatShare(0)).toBe('0%')
    expect(formatShare(1)).toBe('100%')
  })
})
