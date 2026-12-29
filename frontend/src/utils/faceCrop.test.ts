import { describe, it, expect } from 'vitest'
import { cropRegion, cropStyle } from './faceCrop'

describe('cropRegion', () => {
  it('centres a padded square on the face', () => {
    // 1000×500 image, face 100×100 px at (450, 200).
    const r = cropRegion({ x: 0.45, y: 0.4, w: 0.1, h: 0.2 }, 1000, 500, 1.4)!
    expect(r.w * 1000).toBeCloseTo(140)
    expect(r.h * 500).toBeCloseTo(140)
    expect(r.x * 1000).toBeCloseTo(430)
    expect(r.y * 500).toBeCloseTo(180)
  })

  it('uses the longer side of the face in pixels', () => {
    // 200×400 image: w 0.5 → 100 px, h 0.5 → 200 px.
    const r = cropRegion({ x: 0.25, y: 0.25, w: 0.5, h: 0.5 }, 200, 400, 1)!
    expect(r.w * 200).toBeCloseTo(200)
    expect(r.h * 400).toBeCloseTo(200)
  })

  it('shifts the square back inside the image at an edge', () => {
    const r = cropRegion({ x: 0, y: 0.9, w: 0.1, h: 0.1 }, 1000, 1000, 2)!
    expect(r.x).toBe(0)
    expect(r.y + r.h).toBeCloseTo(1)
  })

  it('shrinks the square to the shorter image side', () => {
    const r = cropRegion({ x: 0, y: 0, w: 1, h: 1 }, 300, 200, 1.4)!
    expect(r.w * 300).toBeCloseTo(200)
    expect(r.h).toBeCloseTo(1)
    expect(r.y).toBe(0)
  })

  it('refuses an image without a size', () => {
    expect(cropRegion({ x: 0, y: 0, w: 0.5, h: 0.5 }, 0, 100)).toBeNull()
    expect(cropStyle({ x: 0, y: 0, w: 0.5, h: 0.5 }, 100, NaN)).toBeNull()
  })
})

describe('cropStyle', () => {
  it('scales and offsets the image so the region fills the frame', () => {
    // 1000×1000 image, face 200×200 px at (100, 300).
    const style = cropStyle({ x: 0.1, y: 0.3, w: 0.2, h: 0.2 }, 1000, 1000)!
    // padding 1.4 → side 280 at (60, 260).
    expect(style.width).toBe(`${Math.round((1000 / 280) * 100000) / 1000}%`)
    expect(style.left).toBe(`${Math.round((-60 / 280) * 100000) / 1000}%`)
    expect(style.top).toBe(`${Math.round((-260 / 280) * 100000) / 1000}%`)
    expect(style.position).toBe('absolute')
  })
})
