import type { CSSProperties } from "react"

import "#web/chat/numbered-lines.css"

const NUMBERED = "code-numbered"
const LINE_COUNTER = "code-line"

/** The class and style that number a block's lines from `first` in a gutter the page draws, so a selection or a copy
 * never holds the numbers. */
export function numberedLines(first: number, count: number): { className: string; style: CSSProperties } {
  return {
    className: NUMBERED,
    style: { counterReset: `${LINE_COUNTER} ${first - 1}`, "--code-gutter": `${String(first + count - 1).length}ch` } as CSSProperties,
  }
}
