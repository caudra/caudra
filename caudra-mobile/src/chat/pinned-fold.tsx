import { createContext, useContext, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from "react"
import { Pressable, View, type ViewInstance } from "react-native"

import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const GO_TO_HEADER = "Go to header"
export const COLLAPSE = "Collapse"

interface OpenFold {
  frame: ViewInstance
  header: ViewInstance
  getLine: () => ReactNode
  subscribe: (listener: () => void) => () => void
  collapse: () => void
}

export const FoldViewport = createContext<{
  register: (fold: OpenFold) => () => void
  measure: () => void
} | null>(null)

export function useFoldHeader(line: ReactNode, collapse: (() => void) | null) {
  const viewport = useContext(FoldViewport)
  const frame = useRef<ViewInstance>(null)
  const header = useRef<ViewInstance>(null)
  const current = useRef({ line, collapse })
  const listener = useRef<(() => void) | null>(null)
  useLayoutEffect(() => {
    const changed = current.current.line !== line
    current.current = { line, collapse }
    if (changed) listener.current?.()
  }, [line, collapse])
  const opened = collapse !== null
  useLayoutEffect(() => {
    if (viewport && opened && frame.current && header.current) {
      return viewport.register({
        frame: frame.current, header: header.current,
        getLine: () => current.current.line, collapse: () => current.current.collapse?.(),
        subscribe(heard) { listener.current = heard; return () => { listener.current = null } },
      })
    }
  }, [viewport, opened])
  return { frame, header, onLayout: viewport && collapse ? viewport.measure : undefined }
}

/** Only mounted, expanded folds participate. Among nested headers above the viewport,
 * the last one crossed owns the bar until the end of its body passes the top. */
export function usePinnedFold(contentTop: () => number | undefined, offset: RefObject<number>) {
  const [pinned, setPinned] = useState<OpenFold | null>(null)
  const registry = useMemo(() => {
    const open = new Set<OpenFold>()
    let frame: number | null = null
    let previous: OpenFold | null = null
    function measure() {
      if (frame !== null || (!open.size && !previous)) return
      frame = requestAnimationFrame(() => {
        frame = null
        const origin = open.size ? contentTop() : undefined
        let best: OpenFold | null = null
        let nearest = -Infinity
        if (origin !== undefined) {
          for (const fold of open) {
            const bottom = fold.header.getBoundingClientRect().bottom - origin
            if (bottom <= offset.current && bottom > nearest && fold.frame.getBoundingClientRect().bottom - origin > offset.current) {
              nearest = bottom
              best = fold
            }
          }
        }
        if (best !== previous) {
          previous = best
          setPinned(best)
        }
      })
    }
    return {
      measure,
      register(fold: OpenFold) {
        open.add(fold)
        measure()
        return () => { open.delete(fold); measure() }
      },
      dispose() {
        if (frame !== null) cancelAnimationFrame(frame)
        frame = null
        previous = null
        open.clear()
      },
    }
  }, [contentTop, offset])
  useLayoutEffect(() => registry.dispose, [registry])
  return { registry, pinned }
}

export function PinnedBar({ fold, go }: { fold: OpenFold; go: () => void }) {
  const line = useSyncExternalStore(fold.subscribe, fold.getLine)
  return <View testID="pinned-bar" className="min-w-0 flex-1 flex-row items-center border-b border-border bg-background px-3">
    <Pressable accessibilityRole="button" accessibilityLabel={GO_TO_HEADER} onPress={go} className="min-h-11 min-w-0 flex-1 flex-row items-center">{line}</Pressable>
    <IconButton label={COLLAPSE} icon={icons.up} onPress={() => { go(); fold.collapse() }} />
  </View>
}
