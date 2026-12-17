import { createContext, useContext, useLayoutEffect, useMemo, useRef, useSyncExternalStore, type ReactNode, type RefObject } from "react"
import { Pressable, View, type ViewInstance, type ViewStyle } from "react-native"

import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const GO_TO_HEADER = "Go to header"
export const COLLAPSE = "Collapse"

export interface OpenFold {
  frame: ViewInstance
  header: ViewInstance
  getLine: () => ReactNode
  subscribe: (listener: () => void) => () => void
  collapse: () => void
}

export interface FoldSpan {
  top: number
  bottom: number
  end: number
  height: number
}

interface Pin {
  fold: OpenFold
  key: number
  height: number
  shift: number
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

export function stackPins(spans: readonly FoldSpan[], line: number): { index: number; shift: number }[] {
  const order = spans.map((_, index) => index).sort((a, b) => spans[a]!.top - spans[b]!.top)
  const pins: { index: number; shift: number }[] = []
  let end = Infinity
  for (const index of order) {
    const span = spans[index]!
    if (span.bottom > line || span.end <= line || span.end > end) continue
    pins.push({ index, shift: Math.min(0, span.end - line - span.height) })
    line += span.height
    end = span.end
  }
  return pins
}

function samePins(a: readonly Pin[], b: readonly Pin[]) {
  return a.length === b.length && a.every((pin, index) => pin.fold === b[index]!.fold && pin.height === b[index]!.height && pin.shift === b[index]!.shift)
}

export type PinnedFolds = ReturnType<typeof usePinnedFolds>

export function usePinnedFolds(contentTop: () => number | undefined, offset: RefObject<number>) {
  const registry = useMemo(() => {
    const open = new Map<OpenFold, number>()
    const heights = new WeakMap<OpenFold, number>()
    const listeners = new Set<() => void>()
    let pins: readonly Pin[] = []
    let frame: number | null = null
    let registered = 0
    function measure() {
      if (frame !== null || (!open.size && !pins.length)) return
      frame = requestAnimationFrame(() => {
        frame = null
        const origin = open.size ? contentTop() : undefined
        const folds = [...open.keys()]
        const spans = origin === undefined ? [] : folds.map((fold) => {
          const header = fold.header.getBoundingClientRect()
          const top = header.top - origin
          const bottom = header.bottom - origin
          return { top, bottom, end: fold.frame.getBoundingClientRect().bottom - origin, height: heights.get(fold) ?? bottom - top }
        })
        const next = stackPins(spans, offset.current).map(({ index, shift }) => ({ fold: folds[index]!, key: open.get(folds[index]!)!, height: spans[index]!.height, shift }))
        if (samePins(pins, next)) return
        pins = next
        for (const listener of listeners) listener()
      })
    }
    return {
      measure,
      register(fold: OpenFold) {
        open.set(fold, registered++)
        measure()
        return () => { open.delete(fold); measure() }
      },
      sized(fold: OpenFold, height: number) {
        if (heights.get(fold) === height) return
        heights.set(fold, height)
        measure()
      },
      subscribe(listener: () => void) {
        listeners.add(listener)
        return () => { listeners.delete(listener) }
      },
      pins: () => pins,
      dispose() {
        if (frame !== null) cancelAnimationFrame(frame)
        frame = null
        pins = []
        open.clear()
      },
    }
  }, [contentTop, offset])
  useLayoutEffect(() => registry.dispose, [registry])
  return registry
}

export function PinnedBars({ registry, go }: { registry: PinnedFolds; go: (fold: OpenFold, covered: number) => void }) {
  const pins = useSyncExternalStore(registry.subscribe, registry.pins)
  if (!pins.length) return null
  let covered = 0
  return <View testID="pinned-bars" className="min-w-0 flex-1 overflow-hidden">
    {pins.map((pin, level) => {
      const above = covered
      covered += pin.height
      return <PinnedBar key={pin.key} fold={pin.fold} nested={level > 0} style={{ zIndex: pins.length - level, transform: [{ translateY: pin.shift }] }}
        sized={(height) => registry.sized(pin.fold, height)} go={() => go(pin.fold, above)} />
    })}
  </View>
}

function PinnedBar({ fold, nested, style, sized, go }: {
  fold: OpenFold
  nested: boolean
  style: ViewStyle
  sized: (height: number) => void
  go: () => void
}) {
  const line = useSyncExternalStore(fold.subscribe, fold.getLine)
  return <View testID="pinned-bar" style={style} onLayout={({ nativeEvent }) => sized(nativeEvent.layout.height)}
    className={`flex-row items-center border-b border-border bg-background ${nested ? "border-l pl-2" : "pl-3"}`}>
    <Pressable accessibilityRole="button" accessibilityLabel={GO_TO_HEADER} onPress={go} className="min-h-11 min-w-0 flex-1 flex-row items-center">{line}</Pressable>
    <IconButton label={COLLAPSE} icon={icons.up} onPress={() => { go(); fold.collapse() }} />
  </View>
}
