import { use, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { ChevronDownIcon, ChevronUpIcon, InfoIcon, LoaderCircleIcon, SearchIcon } from "lucide-react"
import { Compartment, EditorState, Text } from "@codemirror/state"
import { EditorView, ViewPlugin, drawSelection, keymap, lineNumbers } from "@codemirror/view"
import { syntaxHighlighting, type LanguageSupport } from "@codemirror/language"
import { getNonce } from "get-nonce"

import { Button } from "#web/components/ui/button"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"
import { useChangeEffect } from "#web/hooks/use-change-effect"
import { cn } from "#web/lib/utils"
import { editing, reading } from "#web/workbench/editing"
import { language, loadedLanguage } from "#web/workbench/language"
import { MinimapButton } from "#web/workbench/minimap-button"
import { minimapHighlight } from "#web/workbench/minimap-frame"
import { useMinimap } from "#web/workbench/minimap-setting"
import { OCCURRENCE_BACKGROUND, mirrorOccurrences, occurrences } from "#web/workbench/occurrences"
import type { HunkAction } from "@/workbench/schema"
import { setWordWrap, wordWrap, wrapSlot } from "#web/workbench/word-wrap"
import { useWordWrap } from "#web/workbench/word-wrap-setting"
import { WrapButton } from "#web/workbench/wrap-button"
import { clearSpacers, spacers } from "./align"
import { PageHeld, ScrollAnchor } from "./anchor"
import { lineActions, metrics, oldNumbers, paintSide, paintUnified, painted, type Handlers, type LineWidgetSpec } from "./editor"
import { FindBar, useDiffFind } from "./find-bar"
import { deletedFind, deletedFindRows, findMarks, setFindMarks } from "./find-highlights"
import { diffHighlight, diffLanguage } from "./highlight"
import { HUNK_KEYS, hunkAt } from "./hunk"
import { LazySyntax } from "./lazy-syntax"
import { DiffMinimap, minimapFeed, type OldDoc } from "./minimap"
import { PARKED_EDITORS } from "./parking"
import { LINE_HEIGHT } from "./sizes"
import { DELETED_OCCURRENCE, deletedOccurrences } from "./occurrences"
import { EVEN_SHARE, keepSidesShare, sidesShare, WHOLE } from "./split-setting"
import { diffModel, engineNote, fallbackStructure, fileLine, lineCount, splitAlignment, splitLayout, unifiedLayout, withoutFinalBreak, type Alignment, type DiffStructure, type Excerpt, type HunkRef, type MoveLink, type Side, type SideLayout } from "./model"
import "./diff.css"

/** Neither side of a split diff gets narrower than this. */
const SIDE_MIN = "200px"
const EVEN = `${EVEN_SHARE}%`
/** A split's group grows with its rows, which the body around it scrolls, and each side scrolls
 * only sideways, in its editor. */
const GROUP_STYLE = { height: "auto" }
const SIDE_STYLE = { overflow: "hidden" }
export const UPDATING = "Updating diff"
export const RESIZE_SIDES = "Resize diff sides"
const LINE_BREAK = /\r?\n/

/** The widths wrapped lines fit in, which set the rows a paint estimates for them. */
const contentWidths = ({ old, new: next }: { old: EditorView | null; new: EditorView | null }) =>
  [old, next].map(view => view?.contentDOM.clientWidth ?? 0).join()
const NO_FOLDS: ReadonlySet<string> = new Set()
const syntaxSlot = new Compartment()
const highlightSlot = new Compartment()
const hunkKeySlot = new Compartment()
const lineActionSlot = new Compartment()
const NO_WIDGETS: LineWidget[] = []

type Views = { old: EditorView | null; new: EditorView | null }

const destroyViews = ({ old, new: next }: Views) => { old?.destroy(); next?.destroy() }

/** Hiding a tab resizes every editor to zero. CodeMirror requests a measure for that resize
 * on a timer, which can fire after the tab reopens and force layout inside every skipped file.
 * It measures again on intersection. Always keep explicit requests with read/write callbacks. */
class FitEditor extends EditorView {
  override requestMeasure: EditorView["requestMeasure"] = request => {
    if (request || this.dom.checkVisibility?.({ contentVisibilityAuto: true }) !== false) super.requestMeasure(request)
  }
}

export type LineWidget = LineWidgetSpec & { render: () => ReactNode }

export type DiffViewProps = {
  path: string
  old: string
  next: string
  /** The server's structure of `old` to `next`, compared here when absent. A new structure
   * must describe the text `next` holds when it arrives; edits before the next one only move
   * what the last one painted. */
  structure?: DiffStructure | null
  /** Where the lines of `old` and `next` sit in the file, when they are only an excerpt of it. */
  excerpt?: Excerpt
  /** Both sides next to each other, for a pane `useSplitFits` finds wide enough. */
  split?: boolean
  /** As tall as its rows rather than scrolling on its own. */
  fit?: boolean
  /** The height, as CSS, a fit diff holds until CodeMirror has measured its line height. */
  reserve?: string
  /** Without the bar of stats and change navigation. */
  compact?: boolean
  /** Makes the new side editable. */
  onChange?: (text: string) => void
  /** The server is comparing an edited draft again. */
  updating?: boolean
  save?: () => void
  /** Controls drawn in each hunk's header, on the new side. */
  hunkActions?: (hunk: HunkRef) => ReactNode
  /** Runs a hunk action on the hunk at the cursor, from its key in `HUNK_KEYS`. */
  onHunkKey?: (action: HunkAction, hunk: HunkRef) => void
  /** Stateful blocks after file lines. Keys must be unique and stable within this diff. */
  lineWidgets?: LineWidget[]
  onLineAction?: (side: Side, line: number, extend: boolean) => void
}

const numbered = (side: Side, excerpt: () => Excerpt | undefined) =>
  lineNumbers({ formatNumber: line => String(fileLine(excerpt(), side, line)) })

/** A read-only side shows the lines the server counts, without an empty one after the final break. */
const shownText = (text: string, editable: boolean) => editable ? text : withoutFinalBreak(text)

const darkClass = () => document.documentElement.classList.contains("dark")
/** Calls `measured` once the editor knows its line height. Until then, which can be long after
 * it reports itself in view and measured, it sizes every line it has not drawn by a guess. */
const linesMeasured = (measured: () => void) => ViewPlugin.define(view => {
  const guess = view.defaultLineHeight
  return { update: update => { if (update.view.defaultLineHeight !== guess) measured() } }
})

function subscribeTheme(listener: () => void) {
  const observer = new MutationObserver(listener)
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
  return () => observer.disconnect()
}

const theme = EditorView.theme({
  "&": { backgroundColor: "var(--background)", color: "var(--foreground)" },
  ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: String(LINE_HEIGHT) },
  ".cm-content": { caretColor: "var(--foreground)", color: "var(--dv-text)" },
  ".cm-gutters": { backgroundColor: "var(--background)", color: "var(--dv-number)", border: "none", borderRight: "2px solid var(--background)" },
  ".cm-cursor, .cm-cursor-secondary": { borderLeftColor: "var(--foreground)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground": { backgroundColor: "color-mix(in srgb, var(--primary) 25%, transparent)" },
  "&.cm-focused": { outline: "none" },
  [`& ::highlight(${DELETED_OCCURRENCE})`]: { backgroundColor: OCCURRENCE_BACKGROUND },
})

/** A file's diff in CodeMirror, from the structure the server sent: both sides next to each
 * other or the new text with old lines between, moved code linked to where it went, layout-only
 * and unchanged runs folded, and each hunk under a header. */
export default function DiffView(props: DiffViewProps) {
  const { path, old, next, fit = false, compact = false, onChange, hunkActions } = props
  const oldHost = useRef<HTMLDivElement>(null)
  const newHost = useRef<HTMLDivElement>(null)
  const main = useRef<HTMLDivElement>(null)
  const body = useRef<HTMLDivElement>(null)
  const map = useRef<DiffMinimap | null>(null)
  const views = useRef<Views>({ old: null, new: null })
  const kept = useRef<{ key: string; views: Views; reclaim: () => void } | null>(null)
  const latest = useRef(props)
  latest.current = props
  const mode = props.split ? "split" : "unified"
  const sideIds = useId()
  const editable = onChange !== undefined
  const actions = hunkActions !== undefined
  const hunkKeys = props.onHunkKey !== undefined
  const commentActions = props.onLineAction !== undefined
  const lineWidgets = props.lineWidgets ?? NO_WIDGETS
  // CodeMirror may discard its wrappers. Moving these targets, rather than changing a
  // portal's target, keeps React state alive even while its line is outside the viewport.
  const lineSlots = useRef(new Map<string, HTMLElement>())
  const widgetHeights = useRef(new Map<string, number>())
  for (const widget of lineWidgets) {
    let slot = lineSlots.current.get(widget.key)
    if (!slot) {
      slot = document.createElement("div")
      slot.className = "dv-line-widget"
      slot.contentEditable = "false"
      slot.dataset.lineWidget = widget.key
      lineSlots.current.set(widget.key, slot)
    }
    slot.dataset.side = widget.side
    slot.dataset.line = String(widget.line)
  }
  const placement = lineWidgets.map(widget => `${widget.key}\n${widget.side}\n${widget.line}`).join("\n")
  const widgetLines = useMemo(() => lineWidgets.length ? lineWidgets.flatMap(widget => {
    const count = lineCount(widget.side === "old" ? old : next)
    const run = props.excerpt?.[widget.side].findLast(([, start]) => start <= widget.line)
    const line = run ? run[0] + widget.line - run[1] : widget.line
    return Number.isInteger(line) && line >= 1 && line <= count && fileLine(props.excerpt, widget.side, line) === widget.line ? [{ key: widget.key, side: widget.side, line }] : []
  }) : NO_WIDGETS, [placement, old, next, props.excerpt])
  const structure = useMemo(() => props.structure ?? fallbackStructure(old, latest.current.next), [props.structure, old, props.structure ? null : next])
  const model = useMemo(() => diffModel(structure, { old, new: latest.current.next }, props.excerpt), [structure, old, props.excerpt])
  const [expanded, setExpanded] = useState(NO_FOLDS)
  const find = useDiffFind(withoutFinalBreak(old), shownText(next, editable), model, mode)
  const revealed = useRef<number | null>(null)
  const [syntax, setSyntax] = useState<{ path: string; support: LanguageSupport | null } | null>(null)
  const loaded = syntax?.path === path ? syntax.support : loadedLanguage(path)
  const support = loaded ? diffLanguage(loaded) : null
  const dark = useSyncExternalStore(subscribeTheme, darkClass)
  const highlighter = diffHighlight(dark)
  const [slots, setSlots] = useState<ReadonlyMap<number, HTMLElement>>(new Map())
  const [change, setChange] = useState(-1)
  const [sized, setSized] = useState(false)
  const [wrap] = useWordWrap()
  const [showMinimap] = useMinimap()
  const minimapShown = showMinimap && !fit
  const shown = useRef({ model, mode, change, deleted: [] as { before: number; old: { start: number; end: number } }[], alignment: null as Alignment | null, old: null as OldDoc | null })
  shown.current = { ...shown.current, model, mode, change }

  const reveal = ({ side, line }: MoveLink["target"]) => {
    const { mode, deleted } = shown.current
    const view = mode === "split" ? views.current[side] : views.current.new
    if (!view) return
    const target = mode === "unified" && side === "old" ? deleted.find(block => line >= block.old.start && line < block.old.end)?.before ?? 1 : line
    const { doc } = view.state
    const at = target <= doc.lines ? doc.line(target).from : doc.length
    view.dispatch({ selection: { anchor: at }, effects: EditorView.scrollIntoView(at, { y: "center" }) })
  }
  const go = (step: number) => {
    const { model: { changes }, change } = shown.current
    if (!changes.length) return
    const index = Math.max(0, Math.min(changes.length - 1, change + step))
    setChange(index)
    reveal({ side: "new", line: changes[index].new })
  }
  const hunkKey = (action: HunkAction, view: EditorView) => {
    const side = view === views.current.old ? "old" : "new"
    const hunk = hunkAt(shown.current.model.hunks, side, view.state.doc.lineAt(view.state.selection.main.head).number)
    if (hunk) latest.current.onHunkKey?.(action, hunk)
    return true
  }
  const anchor = useRef<ScrollAnchor>(null!)
  anchor.current ??= new ScrollAnchor(() => views.current, () => shown.current.alignment)
  const handlers = useRef<Handlers & { go: typeof go; hunkKey: typeof hunkKey; minimap: () => void; sized: () => void }>(null!)
  handlers.current ??= {
    expand: key => setExpanded(current => new Set(current).add(key)),
    reveal: target => reveal(target),
    slot: (hunk, element, mounted) => setSlots(current => {
      if (mounted ? current.get(hunk) === element : current.get(hunk) !== element) return current
      const next = new Map(current)
      if (mounted) next.set(hunk, element)
      else next.delete(hunk)
      return next
    }),
    go: step => go(step),
    hunkKey: (action, view) => hunkKey(action, view),
    minimap: () => map.current?.changed(),
    sized: () => setSized(true),
    lineSlot: key => lineSlots.current.get(key)!,
    lineGap: key => {
      const gap = document.createElement("div")
      gap.className = "dv-widget-gap"
      gap.dataset.lineGap = key
      gap.style.height = `${lineSlots.current.get(key)?.getBoundingClientRect().height ?? 0}px`
      return gap
    },
    widgetHeight: key => widgetHeights.current.get(key) ?? -1,
    lineAction: (side, line, extend) => latest.current.onLineAction?.(side, line, extend),
  }

  useEffect(() => {
    const keys = new Set(lineWidgets.map(widget => widget.key))
    if (!keys.size) return
    const observer = new ResizeObserver(entries => {
      for (const { target } of entries) if (target.isConnected && target instanceof HTMLElement) widgetHeights.current.set(target.dataset.lineWidget!, target.getBoundingClientRect().height)
      for (const view of [views.current.old, views.current.new]) {
        for (const gap of view?.dom.querySelectorAll<HTMLElement>("[data-line-gap]") ?? []) gap.style.height = `${lineSlots.current.get(gap.dataset.lineGap!)?.getBoundingClientRect().height ?? 0}px`
        view?.requestMeasure()
      }
    })
    for (const key of keys) observer.observe(lineSlots.current.get(key)!)
    return () => observer.disconnect()
  }, [placement])

  useEffect(() => {
    if (loadedLanguage(path) !== undefined) return
    let disposed = false
    void language(path).then(loaded => { if (!disposed) setSyntax({ path, support: loaded }) })
    return () => { disposed = true }
  }, [path])

  useEffect(() => {
    const key = `${path}\n${mode}\n${editable}`
    const held = kept.current
    kept.current = null
    held?.reclaim()
    const host = newHost.current
    const keep = (shown: Views) => () => {
      views.current = { old: null, new: null }
      if (host?.isConnected) kept.current = { key, views: shown, reclaim: PARKED_EDITORS.park(host, () => destroyViews(shown)) }
      else destroyViews(shown)
    }
    if (held?.key === key) {
      views.current = held.views
      return keep(held.views)
    }
    if (held) destroyViews(held.views)
    const base = [
      EditorView.cspNonce.of(getNonce() ?? ""), drawSelection(), theme, painted, occurrences, findMarks, syntaxSlot.of([]), highlightSlot.of([]),
      keymap.of([
        { key: "Alt-F5", run: () => { handlers.current.go(1); return true } },
        { key: "Shift-Alt-F5", run: () => { handlers.current.go(-1); return true } },
      ]),
      hunkKeySlot.of([]), wrapSlot.of(wordWrap(wrap)), spacers, anchor.current.extension,
      lineActionSlot.of([]), minimapFeed(() => handlers.current.minimap()),
      linesMeasured(() => handlers.current.sized()),
    ]
    const Editor = fit ? FitEditor : EditorView
    const created = {
      old: mode === "split" && oldHost.current ? new Editor({ parent: oldHost.current, state: EditorState.create({
        doc: withoutFinalBreak(latest.current.old),
        extensions: [base, reading({ path }), numbered("old", () => latest.current.excerpt), EditorState.readOnly.of(true), mirrorOccurrences(() => views.current.new), EditorView.contentAttributes.of({ "aria-label": `Before ${path}` })],
      }) }) : null,
      new: newHost.current ? new Editor({ parent: newHost.current, state: EditorState.create({
        doc: shownText(latest.current.next, editable),
        extensions: [
          base, mode === "unified" ? [oldNumbers, deletedOccurrences, deletedFind] : mirrorOccurrences(() => views.current.old), numbered("new", () => latest.current.excerpt), EditorState.readOnly.of(!editable),
          EditorState.lineSeparator.of(latest.current.next.includes("\r\n") ? "\r\n" : "\n"),
          EditorView.contentAttributes.of({ "aria-label": `After ${path}`, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
          editable ? [
            editing({ path, save: () => latest.current.save?.() }),
            EditorView.updateListener.of(update => { if (update.docChanged) latest.current.onChange?.(update.state.sliceDoc()) }),
          ] : reading({ path }),
        ],
      }) }) : null,
    }
    views.current = created
    revealed.current = null
    return keep(created)
  }, [path, mode, editable])

  const holder = use(PageHeld)
  useEffect(() => holder ? anchor.current.holdBy(holder) : anchor.current.attach(body.current!), [fit, holder])

  useEffect(() => {
    if (!minimapShown || !main.current || !body.current) return
    const created = new DiffMinimap(main.current, body.current, () => ({ views: views.current, model: shown.current.model, old: shown.current.old }))
    map.current = created
    return () => { created.destroy(); map.current = null }
  }, [minimapShown, path, mode, editable])

  useChangeEffect(() => {
    for (const view of [views.current.old, views.current.new]) view?.dispatch({ effects: [
      syntaxSlot.reconfigure(support ?? []), highlightSlot.reconfigure([syntaxHighlighting(highlighter), minimapHighlight.of(highlighter)]),
    ] })
  }, [support, highlighter, path, mode, editable])

  useChangeEffect(() => {
    for (const view of [views.current.old, views.current.new]) if (view) setWordWrap(view, wrap)
  }, [wrap])

  useChangeEffect(() => {
    const keys = hunkKeys ? keymap.of(Object.entries(HUNK_KEYS).map(([action, key]) => ({ key, run: (view: EditorView) => handlers.current.hunkKey(action as HunkAction, view) }))) : []
    for (const view of [views.current.old, views.current.new]) view?.dispatch({ effects: hunkKeySlot.reconfigure(keys) })
  }, [hunkKeys, path, mode, editable])

  useChangeEffect(() => {
    for (const side of ["old", "new"] as const) {
      const view = views.current[side]
      view?.dispatch({ effects: lineActionSlot.reconfigure(commentActions ? lineActions(side, line => fileLine(latest.current.excerpt, side, line), () => lineCount(side === "old" ? latest.current.old : latest.current.next), handlers.current) : []) })
      if (!commentActions) view?.dom.querySelector(".cm-gutters")?.setAttribute("aria-hidden", "true")
    }
  }, [commentActions, path, mode, editable])

  useChangeEffect(() => {
    const view = views.current.old
    const text = withoutFinalBreak(old)
    if (view && view.state.sliceDoc() !== text) view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } })
  }, [old, path, mode, editable])
  useChangeEffect(() => {
    const view = views.current.new
    const text = shownText(next, editable)
    if (view && view.state.sliceDoc() !== text) view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } })
  }, [next, path, mode, editable])

  const paintedWidths = useRef("")
  const [resized, setResized] = useState(0)
  useEffect(() => {
    if (!wrap) return
    const observer = new ResizeObserver(() => { if (contentWidths(views.current) !== paintedWidths.current) setResized(count => count + 1) })
    for (const view of [views.current.old, views.current.new]) if (view) observer.observe(view.contentDOM)
    return () => observer.disconnect()
  }, [wrap, path, mode, editable])

  const oldSyntax = useMemo(() => mode === "unified" && support ? new LazySyntax(support.language.parser, old) : null, [mode, support, old])
  const version = useRef(0)
  useChangeEffect(() => {
    const { old: before, new: after } = views.current
    if (!after) return
    if (wrap) paintedWidths.current = contentWidths(views.current)
    const open = new Set(expanded)
    for (const entry of model.entries) if (entry.kind === "fold" && widgetLines.some(widget => widget.line >= entry[widget.side].start && widget.line < entry[widget.side].end)) open.add(entry.key)
    if (mode === "split") {
      const layout = splitLayout(model, open)
      const measured = wrap ? splitAlignment(model, open) : null
      const spaced = (side: SideLayout) => measured ? { ...side, gaps: [] } : side
      shown.current.deleted = []
      shown.current.alignment = measured
      shown.current.old = null
      before?.dispatch({ effects: [paintSide({ side: "old", doc: before.state.doc, model, layout: spaced(layout.old), actions: false, metrics: metrics(before, wrap), widgets: widgetLines.filter(widget => widget.side === "old") }, handlers.current), ...measured ? [] : [clearSpacers]] })
      after.dispatch({ effects: [paintSide({ side: "new", doc: after.state.doc, model, layout: spaced(layout.new), actions, metrics: metrics(after, wrap), widgets: widgetLines.filter(widget => widget.side === "new") }, handlers.current), ...measured ? [] : [clearSpacers]] })
      anchor.current.align()
      return
    }
    shown.current.alignment = null
    const layout = unifiedLayout(model, open)
    shown.current.deleted = layout.deleted
    const text = { doc: Text.of(old.split(LINE_BREAK)), syntax: oldSyntax, highlighter, version: ++version.current, fileLine: (line: number) => fileLine(props.excerpt, "old", line) }
    shown.current.old = text
    after.dispatch({ effects: paintUnified(after.state.doc, model, layout, text, actions, handlers.current, metrics(after, wrap), widgetLines, commentActions) })
  }, [model, expanded, mode, old, oldSyntax, highlighter, actions, path, editable, props.excerpt, widgetLines, commentActions, wrap, resized])

  useChangeEffect(() => {
    const deleted = mode === "unified" && find.result.matches.some(match => match.side === "old")
      ? deletedFindRows(Text.of(old.split(LINE_BREAK)), find.result.matches, find.match, props.excerpt) : new Map()
    for (const side of ["old", "new"] as const) views.current[side]?.dispatch({ effects: setFindMarks.of({
      matches: find.result.matches.filter(match => match.side === side), current: find.match, deleted,
    }) })
  }, [find.result, find.match, mode, old, props.excerpt, path, editable])

  useEffect(() => {
    const match = find.match
    if (!find.open || !match || revealed.current === find.revision) return
    if (match.fold && !expanded.has(match.fold)) { handlers.current.expand(match.fold); return }
    revealed.current = find.revision
    if (mode === "unified" && match.side === "old") { reveal(match); return }
    views.current[match.side]?.dispatch({ selection: { anchor: match.from, head: match.to }, effects: EditorView.scrollIntoView(match.from, { y: "center" }) })
  }, [find.open, find.match, find.revision, expanded, mode, path, editable])

  useEffect(() => {
    const keys = new Set(lineWidgets.map(widget => widget.key))
    for (const key of lineSlots.current.keys()) if (!keys.has(key)) {
      lineSlots.current.delete(key)
      widgetHeights.current.delete(key)
    }
  }, [placement])

  const note = engineNote(structure.engine)
  const noteLine = note && <p role="note" className={cn("flex items-center gap-1.5 text-xs text-muted-foreground", compact && "border-b px-2 py-1")}>
    <InfoIcon aria-hidden className="size-3.5 shrink-0" />{note}
  </p>
  const changes = model.changes.length
  const sides = { old: `${sideIds}old`, new: `${sideIds}new` }
  const share = useMemo(() => mode === "split" ? sidesShare() : 0, [mode])
  const content = <div ref={body} className={cn("dv-body", !fit && "min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain")}>
    {mode === "split"
      ? <ResizablePanelGroup
        orientation="horizontal"
        style={GROUP_STYLE}
        defaultLayout={{ [sides.old]: share, [sides.new]: WHOLE - share }}
        onLayoutChanged={(layout, { requestedLayout }) => keepSidesShare((requestedLayout ?? layout)[sides.old])}
      >
        <ResizablePanel id={sides.old} defaultSize={EVEN} minSize={SIDE_MIN} style={SIDE_STYLE}><div ref={oldHost} className="dv-side" /></ResizablePanel>
        <ResizableHandle aria-label={RESIZE_SIDES} />
        <ResizablePanel id={sides.new} minSize={SIDE_MIN} style={SIDE_STYLE}><div ref={newHost} className="dv-side" /></ResizablePanel>
      </ResizablePanelGroup>
      : <div ref={newHost} className="dv-side" />}
  </div>
  return <div role="region" aria-label={`Diff for ${path}`} data-layout={mode} onKeyDownCapture={compact ? undefined : find.keyDown} className={cn("dv flex min-w-0 flex-col", !fit && "min-h-0 flex-1")} style={sized ? undefined : { minHeight: props.reserve }}>
    {!compact && <div className="flex min-h-11 shrink-0 flex-wrap items-center gap-2 border-b px-2 text-xs text-muted-foreground">
      {structure.badge && <span className="rounded border px-1.5 py-0.5">{structure.badge}</span>}
      <span className="font-mono"><span className="dv-stat-added">+{structure.stat.added}</span> <span className="dv-stat-removed">-{structure.stat.removed}</span></span>
      {noteLine}
      <span className="flex-1" />
      {editable && <span role="status" className={cn("flex items-center gap-1", !props.updating && "invisible")}>
        <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" />{UPDATING}
      </span>}
      <span aria-live="polite">{changes === 0 ? "No changes" : change < 0 ? `${changes} change${changes === 1 ? "" : "s"}` : `Change ${change + 1} of ${changes}`}</span>
      <WrapButton />
      {!fit && <MinimapButton />}
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Find in diff" title="Find in diff (Ctrl/Cmd+F)" aria-expanded={find.open} onClick={event => find.show(event.currentTarget)}><SearchIcon /></Button>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Previous change" title="Previous change (Shift+Alt+F5)" disabled={change <= 0} onClick={() => go(-1)}><ChevronUpIcon /></Button>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Next change" title="Next change (Alt+F5)" disabled={change >= changes - 1} onClick={() => go(1)}><ChevronDownIcon /></Button>
      {find.open && <FindBar find={find} />}
    </div>}
    {compact && noteLine}
    {fit ? content : <div ref={main} className="flex min-h-0 flex-1">{content}</div>}
    {hunkActions && [...slots].map(([index, slot]) => model.hunks[index] && createPortal(hunkActions(model.hunks[index]), slot, String(index)))}
    {lineWidgets.map(widget => createPortal(widget.render(), lineSlots.current.get(widget.key)!, widget.key))}
  </div>
}
