import { SOURCE_START } from "@/chat/source-spans"

/** An element of a Markdown preview drawn from the source at `start`, at `top` to `bottom` in
 * its scroller's content. */
export type SourceBlock = { start: number; top: number; bottom: number }

/** Where the scroller shows the element drawn from the source at `offset` at its top: the last
 * one that starts at or before it, the innermost where several start together. Null before
 * any element. */
export function topFor(blocks: readonly SourceBlock[], offset: number): number | null {
  let best: SourceBlock | null = null
  for (const block of blocks) if (block.start <= offset && (best === null || block.start >= best.start)) best = block
  return best?.top ?? null
}

/** The source offset of what shows at `top` of the scroller: the innermost element across that
 * line, else the first below it. */
export function offsetAt(blocks: readonly SourceBlock[], top: number): number | null {
  let across: SourceBlock | null = null
  let below: SourceBlock | null = null
  for (const block of blocks) {
    if (block.top <= top && block.bottom > top) {
      if (across === null || block.start >= across.start) across = block
    } else if (block.top > top && (below === null || block.top < below.top)) below = block
  }
  return (across ?? below)?.start ?? null
}

/** The elements inside `scroller` that carry their source offset, placed in its content. */
export function sourceBlocks(scroller: HTMLElement): SourceBlock[] {
  const origin = scroller.getBoundingClientRect().top - scroller.scrollTop
  return [...scroller.querySelectorAll<HTMLElement>(`[${SOURCE_START}]`)].map(element => {
    const { top, bottom } = element.getBoundingClientRect()
    return { start: Number(element.getAttribute(SOURCE_START)), top: top - origin, bottom: bottom - origin }
  })
}
