import { lazy, Suspense, useMemo, type ComponentType, type ReactNode } from "react"

import { readableAsText } from "#web/binary/encoding"
import type { BinarySource } from "#web/binary/source"
import { BinarySummary } from "#web/binary/summary"
import { textSource } from "#web/binary/text-source"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { DIFF_MODE_LABELS, useDiffMode, type DiffMode, type VisualKindName } from "./kind"
import { LOADING_SIDES } from "./pane"

/** Toolbar-sized options whose hit area still reaches 44px on a coarse pointer. */
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"
const NOTE = "px-3 py-6 text-center text-xs text-muted-foreground"

const BinaryText = lazy(async () => ({ default: (await import("#web/binary/text")).BinaryText }))

const PANES: Record<VisualKindName, ComponentType<{ source: BinarySource }>> = {
  image: lazy(async () => ({ default: (await import("./image")).ImageDiff })),
  sheet: lazy(async () => ({ default: (await import("./sheet")).WorkbookDiff })),
  drawing: lazy(async () => ({ default: (await import("./drawing")).DrawingDiff })),
  pdf: lazy(async () => ({ default: (await import("./pdf")).PdfDiff })),
}

type VisualDiffProps = {
  kind: VisualKindName
  source: BinarySource
  /** The changes told as text, offered as Summary. */
  changes?: ReactNode
  /** The file's text diff, offered as Source. Without it, sides read whole are offered decoded. */
  text?: ReactNode
  /** A hex view of the sides, offered as Hex. */
  hex?: (source: BinarySource) => ReactNode
  /** Whether the toolbar sums up the sides' bytes, as for a binary file. */
  summary?: boolean
}

/** A file's change as its kind draws it, told as text, its text, or its bytes: Visual first,
 * Summary, Source and Hex where there are, and the last one chosen for the kind remembered. */
export function VisualDiff({ kind, source, changes, text, hex, summary }: VisualDiffProps) {
  const [remembered, remember] = useDiffMode(kind)
  const Pane = PANES[kind]
  const sourceView = text ?? (readableAsText(source) ? <Suspense fallback={<p role="status" className={NOTE}>{LOADING_SIDES}</p>}><BinaryText source={source} /></Suspense> : undefined)
  const modes: DiffMode[] = ["visual", ...changes ? ["summary"] as const : [], ...sourceView ? ["source"] as const : [], ...hex ? ["hex"] as const : []]
  const mode = modes.includes(remembered) ? remembered : modes[0]
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-auto" data-testid="visual-diff">
    <div className={`flex flex-wrap items-center gap-2 border-b pr-2 ${summary ? "" : "py-1 pl-3"}`}>
      <div className="min-w-0 flex-1">{summary && <BinarySummary old={source.side("old")} next={source.side("new")} />}</div>
      {modes.length > 1 && <ToggleGroup type="single" role="radiogroup" aria-label="Diff view" variant="outline" size="sm" spacing={0} value={mode}
        onValueChange={value => { if (value) remember(value as DiffMode) }}>
        {modes.map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{DIFF_MODE_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>}
    </div>
    {mode === "visual" ? <Suspense fallback={<p role="status" className={NOTE}>{LOADING_SIDES}</p>}><Pane source={source} /></Suspense>
      : mode === "summary" ? changes
      : mode === "source" ? sourceView
      : mode === "hex" ? hex?.(source)
      : null}
  </div>
}

/** A text file whose kind draws, such as an SVG, as `VisualDiff` shows it, with `text` as its
 * Source. An empty or null side is no file. */
export function TextVisualDiff({ path, old, next, ...shown }: Omit<VisualDiffProps, "source" | "summary"> & { path: string; old: string | null; next: string | null }) {
  const source = useMemo(() => textSource(path, old, next), [path, old, next])
  return <VisualDiff source={source} {...shown} />
}
