import { lazy, Suspense, useEffect, useState, type ReactNode } from "react"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { DiffPending } from "#web/diff/pending"
import { formatBytes } from "#web/lib/bytes"
import { previewKind, type MediaItem, type MediaSource, type PreviewKind } from "@/media/model"
import "#web/media/media.css"
import { readableAsText } from "./encoding"
import { PANE, SIDES, type BinarySideName, type BinarySource } from "./source"
import { BinarySummary } from "./summary"

const Preview = lazy(() => import("#web/media/preview"))
const BinaryText = lazy(async () => ({ default: (await import("./text")).BinaryText }))

export const MODE_LABELS = { preview: "Preview", hex: "Hex", text: "Text" }
export const SIDE_LABELS: Record<BinarySideName, string> = { old: "Before", new: "After" }
/** What an absent side says: no old side means the file was added. */
export const ABSENT: Record<BinarySideName, string> = { old: "Added", new: "Deleted" }
export const NO_PREVIEW = "No preview for this file type."
export const LOADING = "Loading…"
const PLAYED_KINDS: ReadonlySet<PreviewKind> = new Set(["audio", "video"])
/** HTML never previews, nor does a drawing, which its viewer reads only as a stored version or a
 * worktree file. Images, workbooks and PDFs draw in their visual diff instead. */
const UNPREVIEWED_KINDS: ReadonlySet<PreviewKind> = new Set(["html", "drawing", "image", "svg", "sheet", "pdf"])
/** Toolbar-sized options whose hit area still reaches 44px on a coarse pointer. */
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"
const NOTE = "px-3 py-6 text-center text-xs text-muted-foreground"

export type BinaryMode = keyof typeof MODE_LABELS
type Loaded = { url?: string; error?: string }
type Sides<T> = Partial<Record<BinarySideName, T>>

/** The kind of viewer the path or either side's content type calls for. */
export function binaryPreviewKind(source: BinarySource): PreviewKind | null {
  const kinds = [
    previewKind({ filename: source.path }),
    ...SIDES.map(side => { const info = source.side(side); return info ? previewKind({ contentType: info.kind }) : null }),
  ]
  return kinds.find(kind => kind !== null && !UNPREVIEWED_KINDS.has(kind)) ?? null
}

/** The modes a diff of `kind` offers: its sides side by side when it previews, then hex and text
 * views of the bytes when offered. */
export function binaryModes(kind: PreviewKind | null, { hex, text }: { hex: boolean; text: boolean }): BinaryMode[] {
  return [...kind ? ["preview"] as const : [], ...hex ? ["hex"] as const : [], ...text ? ["text"] as const : []]
}

/** Where a hex or text view of the bytes will be, as tall as it will draw. */
export function PanePending() {
  return <div className={PANE}><DiffPending /></div>
}

function failure(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/** Each side's URL while `wanted`. Every `blob:` URL the source hands over is revoked once done with. */
function useSideUrls(source: BinarySource, wanted: boolean): Sides<Loaded> {
  const [loaded, setLoaded] = useState<Sides<Loaded>>({})
  useEffect(() => {
    setLoaded({})
    if (!wanted) return
    const controller = new AbortController()
    const { signal } = controller
    const made: string[] = []
    const keep = (url: string) => {
      if (url.startsWith("blob:")) {
        if (signal.aborted) URL.revokeObjectURL(url)
        else made.push(url)
      }
      return url
    }
    for (const side of SIDES) {
      if (!source.side(side)) continue
      source.url(side, signal).then(keep).then(
        url => { if (!signal.aborted) setLoaded(previous => ({ ...previous, [side]: { url } })) },
        error => { if (!signal.aborted) setLoaded(previous => ({ ...previous, [side]: { error: failure(error) } })) },
      )
    }
    return () => {
      controller.abort()
      for (const url of made) URL.revokeObjectURL(url)
    }
  }, [source, wanted])
  return loaded
}

type BinaryDiffProps = {
  source: BinarySource
  /** A hex view of the sides, offered as one more mode when given. */
  hex?: (source: BinarySource) => ReactNode
}

/** A binary file's change: its summary, then its sides as the viewer for its kind shows them. */
export function BinaryDiff({ source, hex }: BinaryDiffProps) {
  const old = source.side("old")
  const next = source.side("new")
  const kind = binaryPreviewKind(source)
  const urls = useSideUrls(source, kind !== null && PLAYED_KINDS.has(kind))
  const modes = binaryModes(kind, { hex: !!hex, text: readableAsText(source) })
  const [chosen, setChosen] = useState<BinaryMode | null>(null)
  const mode = chosen && modes.includes(chosen) ? chosen : modes[0]
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-auto">
    <div className="flex flex-wrap items-center gap-2 border-b pr-2">
      <div className="min-w-0 flex-1"><BinarySummary old={old} next={next} /></div>
      {modes.length > 1 && <ToggleGroup type="single" role="radiogroup" aria-label="Binary view" variant="outline" size="sm" spacing={0} value={mode}
        onValueChange={value => { if (value) setChosen(value as BinaryMode) }}>
        {modes.map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{MODE_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>}
    </div>
    {mode === "hex" ? hex?.(source)
      : mode === "text" ? <Suspense fallback={<PanePending />}><BinaryText source={source} /></Suspense>
      : mode ? <SideBySide source={source} kind={kind!} urls={urls} />
      : null}
  </div>
}

/** Old and new beside each other, stacked where the pane is narrow. */
function SideBySide({ source, kind, urls }: { source: BinarySource; kind: PreviewKind; urls: Sides<Loaded> }) {
  return <div className="@container">
    <div className="grid gap-3 p-3 @lg:grid-cols-2">
      {SIDES.map(side => {
        const info = source.side(side)
        return <figure key={side} aria-label={SIDE_LABELS[side]} className="flex min-w-0 flex-col gap-1">
          <figcaption className="text-xs font-medium text-muted-foreground">{SIDE_LABELS[side]}</figcaption>
          {!info ? <p className={`${NOTE} rounded-md border border-dashed`}>{ABSENT[side]}</p>
            : <SidePreview source={source} kind={kind} side={side} loaded={urls[side]} />}
          {info?.size != null && <span className="text-xs tabular-nums text-muted-foreground">{formatBytes(info.size)}</span>}
        </figure>
      })}
    </div>
  </div>
}

function mediaItem(kind: PreviewKind, title: string, source: MediaSource): MediaItem | null {
  if (kind === "pdf") return { kind, title, source, pages: 0 }
  if (kind === "html") return null
  return { kind, title, source }
}

/** A side a media viewer shows: audio and video play from their URL, and the rest open
 * in the viewer the source names it for. */
function SidePreview({ source, kind, side, loaded }: { source: BinarySource; kind: PreviewKind; side: BinarySideName; loaded?: Loaded }) {
  const title = `${SIDE_LABELS[side]}: ${source.path}`
  if (PLAYED_KINDS.has(kind)) {
    if (!loaded?.url) return <p role="status" className={NOTE}>{loaded?.error ?? LOADING}</p>
    return kind === "audio" ? <audio controls src={loaded.url} aria-label={title} className="w-full" />
      : <video controls playsInline src={loaded.url} aria-label={title} className="max-h-80 w-full bg-muted" />
  }
  const item = source.media && mediaItem(kind, title, source.media(side))
  return item ? <div className="flex h-96 min-h-0 flex-col overflow-hidden rounded-md border"><Suspense fallback={<p className={NOTE}>{LOADING}</p>}><Preview item={item} /></Suspense></div>
    : <p className={NOTE}>{NO_PREVIEW}</p>
}
