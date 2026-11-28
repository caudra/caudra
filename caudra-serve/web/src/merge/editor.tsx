import { useEffect, useMemo, useRef, useState } from "react"
import { Annotation, Compartment, EditorState, Transaction, type Extension } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, lineNumbers } from "@codemirror/view"
import { getNonce } from "get-nonce"
import { ChevronDownIcon, ChevronUpIcon } from "lucide-react"
import { useDefaultLayout } from "react-resizable-panels"

import { Button } from "#web/components/ui/button"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"
import { dispatchKey, keyContext } from "#web/lib/keybindings"
import type { ConflictReveal } from "@/store/center"
import { editorTheme } from "#web/workbench/editor-theme"
import { WorkbenchDialog, type ActionDialog } from "#web/workbench/dialogs"
import { editing, reading } from "#web/workbench/editing"
import { find } from "#web/workbench/find"
import { followTheme, highlighting } from "#web/workbench/highlighting"
import { language } from "#web/workbench/language"
import { occurrences } from "#web/workbench/occurrences"
import type { FileConflict } from "@/workbench/schema"
import { setWordWrap, wordWrap, wrapSlot } from "#web/workbench/word-wrap"
import { useWordWrap } from "#web/workbench/word-wrap-setting"
import { WrapButton } from "#web/workbench/wrap-button"
import {
  inputExtension, lineIndex, lineStart, place, placed, placeRegions, replaceResult, resultExtension, settle, showTakes, sideRange,
  type Accept, type Pane, type Placed,
} from "./extensions"
import { inputs, mapLine, starting, track, unresolved } from "./model"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"

/** How long the pane the user scrolls leads, so the panes it scrolls do not scroll it back. */
const SCROLL_LEAD_MS = 150
const MERGE_SPLIT = "caudra-merge-split"
const INPUTS_SPLIT = "caudra-merge-inputs"
const MIN_PANE = "80px"
export const MERGE_KEYS = { next: "alt+f5", previous: "shift+alt+f5" } as const
export const COMPLETE_MERGE = "Complete Merge"
export const RESET_RESULT = "Reset Result"
export const SHOW_BASE = "Show Base"
const fromDocument = Annotation.define<boolean>()
const INPUT_PANES: Pane[] = ["incoming", "base", "current"]
const PANE_TITLES: Record<Pane, string> = { incoming: "Incoming", base: "Base", current: "Current" }

type PaneKey = Pane | "result"

export function remainingLabel(count: number): string {
  return count === 0 ? "No conflicts remaining" : `${count} ${count === 1 ? "conflict" : "conflicts"} remaining`
}

export function conflictsLabel(count: number): string {
  return count === 0 ? "No conflicts" : `${count} ${count === 1 ? "conflict" : "conflicts"}`
}

/** A merge the user resolves into the file on disk. */
type Editing = {
  /** The file's text in this page, and whether that is still the file on disk. */
  draft: string
  onDisk: boolean
  busy: boolean
  /** Keeps the Result as the file's draft. */
  update: (draft: string) => void
  complete: (contents: string) => Promise<void>
}

type EditorProps = {
  path: string
  conflict: FileConflict
  focused: boolean
  reveal: ConflictReveal | undefined
  /** Absent for a preview, which shows the merge's own Result and takes no edits. */
  editing?: Editing
}

/** Creates an editor for one pane in `parent`, and returns what destroys it. */
function mount(parent: HTMLElement, path: string, text: string, label: string, editable: boolean, wrap: boolean, extensions: Extension): { view: EditorView; dispose: () => void } {
  const syntax = new Compartment()
  const highlight = new Compartment()
  const view = new EditorView({ parent, state: EditorState.create({
    doc: text,
    extensions: [
      EditorView.cspNonce.of(getNonce() ?? ""), EditorState.readOnly.of(!editable), lineNumbers(), drawSelection(), highlightActiveLine(),
      highlight.of(highlighting()), syntax.of([]), editorTheme, wrapSlot.of(wordWrap(wrap)), occurrences,
      EditorState.lineSeparator.of(text.includes("\r\n") ? "\r\n" : "\n"),
      EditorView.contentAttributes.of({ "aria-label": label, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
      find, editable ? editing({ path }) : reading({ path }),
      extensions,
    ],
  }) })
  const unfollow = followTheme(view, highlight)
  let disposed = false
  void language(path).then(extension => { if (!disposed) view.dispatch({ effects: syntax.reconfigure(extension ?? []) }) })
  return { view, dispose: () => { disposed = true; unfollow(); view.destroy() } }
}

type PaneProps = { title: string; detail: string; create: (parent: HTMLElement) => () => void }

/** A titled pane holding the editor `create` makes once it mounts. */
function MergePane({ title, detail, create }: PaneProps) {
  const host = useRef<HTMLDivElement>(null)
  const make = useRef(create)
  useEffect(() => make.current(host.current!), [])
  return <section aria-label={title} className="flex h-full min-h-0 min-w-0 flex-col">
    <header className="flex h-7 shrink-0 items-center gap-2 border-b bg-muted px-2 text-xs">
      <span className="font-medium">{title}</span>
      {detail && <span className="min-w-0 truncate font-mono text-muted-foreground" title={detail}>{detail}</span>}
    </header>
    <div ref={host} className="wb-editor min-h-0 flex-1" />
  </section>
}

/** A text conflict as Incoming and Current above the Result, with the Base
 * between them on request. Each conflict takes a side, both, or their
 * combination; the panes scroll together, conflict by conflict. */
export function MergeEditor({ path, conflict, focused, reveal, editing }: EditorProps) {
  const draft = editing?.draft
  const source = useMemo(() => ({ regions: conflict.regions, lines: inputs(conflict) }), [conflict])
  const [start] = useState(() => starting(conflict, draft ?? null, editing?.onDisk ?? true))
  const [located, setLocated] = useState(start.located)
  const [regions, setRegions] = useState<readonly Placed[]>([])
  const [showBase, setShowBase] = useState(false)
  const [confirm, setConfirm] = useState<ActionDialog | null>(null)
  const views = useRef<Partial<Record<PaneKey, EditorView>>>({})
  const written = useRef(start.text === draft)
  const props = useRef({ update: editing?.update })
  props.current = { update: editing?.update }
  const leader = useRef<{ pane: PaneKey; until: number } | null>(null)
  const outer = useDefaultLayout({ id: MERGE_SPLIT })
  const inner = useDefaultLayout({ id: `${INPUTS_SPLIT}-${showBase ? "base" : "sides"}` })
  const remaining = unresolved(regions.map(region => region.take))
  const [wrap] = useWordWrap()
  const wrapping = useRef(wrap)
  wrapping.current = wrap
  useEffect(() => {
    for (const view of Object.values(views.current)) setWordWrap(view, wrap)
  }, [wrap])

  const anchors = (pane: PaneKey, view: EditorView): number[] => {
    const { doc } = view.state
    const result = views.current.result?.state
    const points = (result?.field(placed) ?? []).flatMap(region => {
      if (pane !== "result") return [...sideRange(source.regions[region.index]!, pane)]
      return [lineIndex(doc, region.from), lineIndex(doc, region.to)]
    })
    return [0, ...points, lineIndex(doc, doc.length)]
  }
  const topLine = (view: EditorView) => {
    const y = Math.max(0, view.scrollDOM.getBoundingClientRect().top - view.documentTop)
    const block = view.lineBlockAtHeight(y)
    return lineIndex(view.state.doc, block.from) + Math.min(1, Math.max(0, (y - block.top) / Math.max(1, block.height)))
  }
  const scrollToLine = (view: EditorView, line: number) => {
    const { doc } = view.state
    const whole = Math.floor(line)
    const block = view.lineBlockAt(lineStart(doc, Math.min(whole, doc.lines - 1)))
    const target = block.top + (line - whole) * block.height
    view.scrollDOM.scrollTop += target - (view.scrollDOM.getBoundingClientRect().top - view.documentTop)
  }
  const follow = (pane: PaneKey) => {
    const now = performance.now()
    if (leader.current && leader.current.pane !== pane && now < leader.current.until) return
    leader.current = { pane, until: now + SCROLL_LEAD_MS }
    const view = views.current[pane]
    if (!view) return
    const line = topLine(view)
    const from = anchors(pane, view)
    for (const [other, target] of Object.entries(views.current) as [PaneKey, EditorView][]) {
      if (other !== pane) scrollToLine(target, mapLine(from, anchors(other, target), line))
    }
  }
  const attach = (pane: PaneKey, view: EditorView) => {
    views.current[pane] = view
    const listener = () => follow(pane)
    view.scrollDOM.addEventListener("scroll", listener)
    return () => { view.scrollDOM.removeEventListener("scroll", listener); delete views.current[pane] }
  }

  const showRegions = (next: readonly Placed[]) => {
    setRegions(next)
    const shown = new Map(next.map((region, position) => [region.index, { position, take: region.take }]))
    for (const pane of INPUT_PANES) views.current[pane]?.dispatch({ effects: showTakes.of(shown) })
  }
  const accept: Accept = (position, change) => {
    const result = views.current.result
    const region = result?.state.field(placed)[position]
    if (result && region) settle(result, position, change(region.take))
  }
  const createInput = (pane: Pane) => (parent: HTMLElement) => {
    const text = pane === "current" ? conflict.current : pane === "incoming" ? conflict.incoming : conflict.base
    const { view, dispose } = mount(parent, path, text ?? "", `${PANE_TITLES[pane]} side of ${path}`, false, wrapping.current, inputExtension(pane, source, editing ? accept : null))
    const detach = attach(pane, view)
    const result = views.current.result
    if (!result) return () => { detach(); dispose() }
    view.dispatch({ effects: showTakes.of(new Map(result.state.field(placed).map((region, position) => [region.index, { position, take: region.take }]))) })
    const frame = requestAnimationFrame(() => {
      leader.current = { pane: "result", until: performance.now() + SCROLL_LEAD_MS }
      scrollToLine(view, mapLine(anchors("result", result), anchors(pane, view), topLine(result)))
    })
    return () => { cancelAnimationFrame(frame); detach(); dispose() }
  }
  const createResult = (parent: HTMLElement) => {
    const doc = EditorState.create({ doc: start.text, extensions: EditorState.lineSeparator.of(start.text.includes("\r\n") ? "\r\n" : "\n") }).doc
    const listener = EditorView.updateListener.of(change => {
      const before = change.startState.field(placed)
      const after = change.state.field(placed)
      if (before !== after) showRegions(after)
      if (!change.docChanged || change.transactions.some(transaction => transaction.annotation(fromDocument))) return
      written.current = true
      props.current.update?.(change.state.sliceDoc())
    })
    const { view, dispose } = mount(parent, path, start.text, `Result of ${path}`, editing !== undefined, wrapping.current, [resultExtension(source, place(doc, start.tracked)), listener])
    const detach = attach("result", view)
    showRegions(view.state.field(placed))
    return () => { detach(); dispose() }
  }

  useEffect(() => {
    const view = views.current.result
    if (!view || draft === undefined || !written.current || view.state.sliceDoc() === draft) return
    const next = track(conflict, draft)
    const doc = view.state.toText(draft)
    setLocated(next.located)
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: doc },
      selection: { anchor: Math.min(view.state.selection.main.head, doc.length) },
      effects: placeRegions.of(place(doc, next.tracked)),
      annotations: [fromDocument.of(true), Transaction.addToHistory.of(false)],
    })
  }, [draft])

  const show = (region: Placed) => {
    const view = views.current.result
    if (!view) return
    leader.current = null
    view.dispatch({ selection: { anchor: region.from }, effects: EditorView.scrollIntoView(region.from, { y: "center" }) })
    moveKeyboardTo(view.contentDOM)
  }
  const step = (forward: boolean) => {
    const view = views.current.result
    const all = view?.state.field(placed) ?? []
    if (!view || all.length === 0) return
    const open = all.filter(region => region.take === "base")
    const candidates = open.length > 0 ? open : all
    const head = view.state.selection.main.head
    show(forward ? candidates.find(region => region.from > head) ?? candidates[0]! : candidates.findLast(region => region.from < head) ?? candidates.at(-1)!)
  }
  useEffect(() => {
    const all = views.current.result?.state.field(placed) ?? []
    if (reveal && all.length > 0) show(all[Math.min(reveal.index, all.length - 1)]!)
  }, [reveal?.nonce])
  useEffect(() => {
    if (!focused) return
    const handle = (event: KeyboardEvent) => dispatchKey(event, [
      { id: "next-conflict", keys: MERGE_KEYS.next, label: "Next conflict", when: context => !context.dialog && !context.terminal, run: () => step(true) },
      { id: "previous-conflict", keys: MERGE_KEYS.previous, label: "Previous conflict", when: context => !context.dialog && !context.terminal, run: () => step(false) },
    ], keyContext(event.target, true), /Mac|iPhone|iPad/.test(navigator.platform))
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [focused])

  const reset = () => {
    const view = views.current.result
    const fresh = starting(conflict, null, true)
    setLocated(true)
    if (view) replaceResult(view, fresh.text, fresh.tracked)
  }
  const finish = ({ complete }: Editing) => {
    const contents = views.current.result?.state.sliceDoc()
    if (contents === undefined) return
    if (remaining === 0) {
      void complete(contents)
      return
    }
    setConfirm({
      title: "Complete with unresolved conflicts?",
      description: `${remainingLabel(remaining)}. ${remaining === 1 ? "It keeps" : "They keep"} the base text in the Result.`,
      action: COMPLETE_MERGE,
      run: () => complete(contents),
    })
  }

  const inputPane = (pane: Pane) => <ResizablePanel id={pane} minSize={MIN_PANE}>
    <MergePane title={PANE_TITLES[pane]} detail={conflict.labels[pane] ?? ""} create={createInput(pane)} />
  </ResizablePanel>
  return <>
    <div className="flex min-h-11 shrink-0 flex-wrap items-center border-b px-1">
      <span className="min-w-0 flex-1 truncate px-2 text-xs">
        <span className="max-sm:hidden"><span className="font-mono">{path}</span> · </span><span role="status" data-testid="merge-remaining">{!editing ? conflictsLabel(remaining) : located ? remainingLabel(remaining) : "Your edits moved the conflicts, so they are not marked"}</span>
      </span>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Previous conflict" title={`Previous conflict (${MERGE_KEYS.previous})`} disabled={regions.length === 0} onClick={() => step(false)}><ChevronUpIcon /></Button>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Next conflict" title={`Next conflict (${MERGE_KEYS.next})`} disabled={regions.length === 0} onClick={() => step(true)}><ChevronDownIcon /></Button>
      <div className="flex items-center max-sm:basis-full max-sm:justify-end">
        <WrapButton />
        <button className="wb-action" aria-pressed={showBase} onClick={() => setShowBase(!showBase)}>{SHOW_BASE}</button>
        {editing && <>
          <button className="wb-action" onClick={reset}>{RESET_RESULT}</button>
          <Button size="sm" className="mx-1 min-h-9" disabled={editing.busy} onClick={() => finish(editing)}>{editing.busy ? "Completing…" : COMPLETE_MERGE}</Button>
        </>}
      </div>
    </div>
    <ResizablePanelGroup orientation="vertical" className="min-h-0 flex-1" defaultLayout={outer.defaultLayout} onLayoutChanged={outer.onLayoutChanged}>
      <ResizablePanel id="inputs" defaultSize="45%" minSize={MIN_PANE}>
        <ResizablePanelGroup key={String(showBase)} orientation="horizontal" defaultLayout={inner.defaultLayout} onLayoutChanged={inner.onLayoutChanged}>
          {inputPane("incoming")}
          <ResizableHandle aria-label="Resize Incoming" />
          {showBase && <>{inputPane("base")}<ResizableHandle aria-label="Resize Base" /></>}
          {inputPane("current")}
        </ResizablePanelGroup>
      </ResizablePanel>
      <ResizableHandle aria-label="Resize Result" />
      <ResizablePanel id="result" defaultSize="55%" minSize={MIN_PANE}>
        <MergePane title="Result" detail={path} create={createResult} />
      </ResizablePanel>
    </ResizablePanelGroup>
    {confirm && <WorkbenchDialog action={confirm} close={() => setConfirm(null)} />}
  </>
}
