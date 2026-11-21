import { useEffect, useState } from "react"

import { loadParser, syntaxName } from "@/highlight/languages"
import { highlightCode, parsersFor, type Highlighted } from "@/highlight/tokens"

/** How long one render, and then each later turn of the event loop, works on a block's colours,
 * so a long block never holds the thread for long. */
const SLICE_MS = 8

/** A code block's colours in the language its fence names: none for a language without a parser,
 * and none until that parser has loaded and the block is parsed, a slice of time at a time. A
 * parser that fails to load leaves the block plain. */
export function useHighlighted(text: string, fence: string | null): Highlighted | null {
  const name = syntaxName(fence)
  const [, setFinished] = useState<Highlighted | null>(null)
  const highlighted = name ? highlightCode(text, name, SLICE_MS) : null
  const waiting = name !== null && highlighted === null
  useEffect(() => {
    if (!name || !waiting) return
    let timer: ReturnType<typeof setTimeout> | undefined
    let current = true
    const step = () => {
      if (!current) return
      const done = highlightCode(text, name, SLICE_MS)
      if (done) setFinished(done)
      else timer = setTimeout(step, 0)
    }
    Promise.all(parsersFor(text, name).map(loadParser)).then(step, () => {})
    return () => {
      current = false
      clearTimeout(timer)
    }
  }, [text, name, waiting])
  return highlighted
}
