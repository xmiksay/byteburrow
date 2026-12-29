/**
 * The colour names the worker's `analyze` op may store (`meta.custom.colors`) with their sRGB
 * anchors — a copy of `PALETTE` in `worker/src/api/analyze.rs`, in the same order (one entry per
 * line: a core unit test in `src/web/photo/filter.rs` compares them). Core rejects any other name
 * in a result and in the photo listing's `?color=` filter.
 */
export const PHOTO_PALETTE: readonly (readonly [string, string])[] = [
  ['black', '#000000'],
  ['white', '#ffffff'],
  ['gray', '#808080'],
  ['silver', '#c0c0c0'],
  ['red', '#ff0000'],
  ['crimson', '#dc143c'],
  ['maroon', '#800000'],
  ['salmon', '#fa8072'],
  ['pink', '#ffc0cb'],
  ['orange', '#ffa500'],
  ['brown', '#a52a2a'],
  ['beige', '#f5f5dc'],
  ['tan', '#d2b48c'],
  ['gold', '#ffd700'],
  ['yellow', '#ffff00'],
  ['olive', '#808000'],
  ['lime', '#00ff00'],
  ['green', '#008000'],
  ['teal', '#008080'],
  ['turquoise', '#40e0d0'],
  ['cyan', '#00ffff'],
  ['sky blue', '#87ceeb'],
  ['blue', '#0000ff'],
  ['navy', '#000080'],
  ['indigo', '#4b0082'],
  ['purple', '#800080'],
  ['violet', '#ee82ee'],
  ['magenta', '#ff00ff'],
  ['lavender', '#e6e6fa'],
]

const HEX = new Map(PHOTO_PALETTE)

/** Whether `name` is a palette colour (the only values `?color=` accepts). */
export const isPaletteColor = (name: string): boolean => HEX.has(name)

/** CSS colour of a palette name; a name this build does not know shows as gray. */
export const paletteHex = (name: string): string => HEX.get(name) ?? '#808080'

/** A colour's share as a whole percentage for display, e.g. 0.416 → "42%". */
export const formatShare = (share: number): string => `${Math.round(share * 100)}%`
