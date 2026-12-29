// Square face crops out of a stored thumbnail, in CSS only (ADR 0020: core
// decodes no images). The face box is normalised to the image (0..1); the
// thumbnail keeps the image's aspect ratio, so its natural size is enough.

import type { FaceRef } from '../api'

export type FaceBox = FaceRef['bbox']

/** Room around the face, as a factor of its longer side. */
export const CROP_PADDING = 1.4

/**
 * The square region (normalised x/y offsets and side lengths) to show for `box`
 * in an image of `width` × `height` px: centred on the face, padded, and shifted
 * (or shrunk) to stay inside the image. `null` for an unusable image size.
 */
export function cropRegion(
  box: FaceBox,
  width: number,
  height: number,
  padding = CROP_PADDING,
): { x: number; y: number; w: number; h: number } | null {
  if (!(width > 0 && height > 0)) return null
  const side = Math.min(Math.max(box.w * width, box.h * height) * padding, width, height)
  const cx = (box.x + box.w / 2) * width
  const cy = (box.y + box.h / 2) * height
  const left = clamp(cx - side / 2, 0, width - side)
  const top = clamp(cy - side / 2, 0, height - side)
  return { x: left / width, y: top / height, w: side / width, h: side / height }
}

/**
 * Inline style placing the whole image inside a square, `overflow: hidden`
 * frame so that exactly the crop region fills the frame.
 */
export function cropStyle(box: FaceBox, width: number, height: number): Record<string, string> | null {
  const r = cropRegion(box, width, height)
  if (!r) return null
  const pct = (v: number) => `${round(v * 100)}%`
  return {
    position: 'absolute',
    width: pct(1 / r.w),
    height: pct(1 / r.h),
    left: pct(-r.x / r.w),
    top: pct(-r.y / r.h),
    maxWidth: 'none',
  }
}

function clamp(v: number, lo: number, hi: number): number {
  return Math.min(Math.max(v, lo), Math.max(lo, hi))
}

function round(v: number): number {
  return Math.round(v * 1000) / 1000
}
