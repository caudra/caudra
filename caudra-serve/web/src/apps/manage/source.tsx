import "#web/workbench/workbench.css"

import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"
import { ChevronRightIcon, CopyIcon, FileIcon, FolderIcon, MessageSquarePlusIcon } from "lucide-react"
import { cn } from "cn"

import type { AppRevision, SourceFile } from "@/apps/api"
import { sourceContext } from "@/apps/source"
import { shortDigest } from "@/apps/text"
import type { Context } from "@/composer/draft"
import { useAppSource } from "@/headless/use-apps"
import { byteSize } from "@/chat/tools/output"
import { keyLabel, MAC } from "#web/annotate/keys"
import { changeTree, type ChangeNode } from "#web/changes/tree"
import { SelectionOffer } from "#web/chat/cite"
import { CITE_KEYS, citeInto, editorSelectionContext, type CiteDestination, type EditorSelection } from "#web/chat/cite-source"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuLabel, ContextMenuShortcut, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { useCoarsePointer } from "#web/hooks/use-mobile"
import { copy } from "#web/lib/clipboard"
import { useAddAppContext } from "./add-context"
import type { AppSearch } from "./address"

const CodeEditor = lazy(() => import("#web/workbench/code-editor"))

export const REVISION = "Revision"
export const LOADING_SOURCE = "Loading source…"
export const NOT_TEXT = "This file is not text, so it is not shown here."
export const TOO_LARGE = "This file is too large to show here."
export const OVER_BUDGET = "The files before this one filled the page's size limit, so this one is not shown."
export const READ_ONLY = "Read-only. To change the app, use Edit in a session."
export const ADD_TO_CHAT = "Add to chat"
export const COPY = "Copy"
export const SELECT_LINES = "Select lines to add them to the chat."
export const SHOW_ACTIVE = "Show the active revision"
const ENTRY = "app.ts"
const ROW = "flex min-h-8 w-full min-w-0 items-center gap-1.5 rounded-md px-2 text-left text-sm hover:bg-accent hover:text-accent-foreground pointer-coarse:min-h-11"
const OMITTED: Record<NonNullable<SourceFile["omitted"]>, string> = { binary: NOT_TEXT, too_large: TOO_LARGE, over_budget: OVER_BUDGET }

export function revisionOption(revision: AppRevision): string {
  return revision.active ? `${shortDigest(revision.revision)} (active)` : shortDigest(revision.revision)
}

export function noRevision(revision: string): string {
  return `The app's history has no revision ${shortDigest(revision)}.`
}

export function noFile(path: string, revision: string): string {
  return `Revision ${shortDigest(revision)} has no file ${path}.`
}

export function showFile(path: string): string {
  return `Show ${path}`
}

function SourceNode({ node, current, pick }: { node: ChangeNode<SourceFile>; current: string | undefined; pick: (path: string) => void }) {
  const [open, setOpen] = useState(true)
  if (node.kind === "file") {
    const chosen = node.path === current
    return (
      <li>
        <button type="button" className={cn(ROW, chosen && "bg-accent text-accent-foreground")} aria-current={chosen ? "page" : undefined} onClick={() => pick(node.path)} data-testid="source-file" data-path={node.path}>
          <FileIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          <span className="truncate font-mono text-xs">{node.name}</span>
        </button>
      </li>
    )
  }
  return (
    <li>
      <button type="button" className={ROW} aria-expanded={open} onClick={() => setOpen(!open)}>
        <ChevronRightIcon aria-hidden className={cn("size-4 shrink-0 transition-transform motion-reduce:transition-none", open && "rotate-90")} />
        <FolderIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <span className="truncate font-mono text-xs">{node.name}</span>
      </button>
      {open && (
        <ul className="pl-4">
          {node.children.map((child) => <SourceNode key={child.path} node={child} current={current} pick={pick} />)}
        </ul>
      )}
    </li>
  )
}

/** One file, read-only. Its selected lines go to the chat through the offer over the selection, the cite shortcut, or
 * the context menu, which also copies them. A touch screen keeps its own selection gestures and has no menu. */
function FileView({ app, revision, file }: { app: string; revision: string; file: SourceFile & { text: string } }) {
  const box = useRef<HTMLDivElement>(null)
  const coarse = useCoarsePointer()
  const { add, unavailable } = useAddAppContext()
  const adding = useRef(add)
  adding.current = add
  const [destination] = useState<CiteDestination>(() => (context: Context) => adding.current(context))
  const [picked, setPicked] = useState<Context | null>(null)
  useEffect(() => (box.current ? citeInto(box.current, destination) : undefined), [destination])
  const cite = (lines: EditorSelection) => sourceContext(app, revision, file.path, lines)
  return (
    <>
      <ContextMenu onOpenChange={(open) => open && box.current && setPicked(editorSelectionContext(box.current))}>
        <ContextMenuTrigger asChild disabled={coarse}>
          <div ref={box} className="workbench flex h-[70vh] min-h-80 flex-col overflow-hidden rounded-md border" data-testid="source-editor">
            <Suspense fallback={<p role="status" className="p-3 text-sm text-muted-foreground">{LOADING_SOURCE}</p>}>
              <CodeEditor key={`${revision}:${file.path}`} path={file.path} value={file.text} line={1} reveal={0} cite={cite} />
            </Suspense>
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent className="max-w-72">
          <ContextMenuItem disabled={!picked || unavailable !== null} onSelect={() => picked && destination(picked)} data-testid="source-add-to-chat">
            <MessageSquarePlusIcon />
            {ADD_TO_CHAT}
            <ContextMenuShortcut>{keyLabel(CITE_KEYS, MAC)}</ContextMenuShortcut>
          </ContextMenuItem>
          <ContextMenuItem disabled={!picked} onSelect={() => picked && copy(picked.text, picked.label)}>
            <CopyIcon />
            {COPY}
          </ContextMenuItem>
          {(!picked || unavailable) && <ContextMenuLabel className="text-xs font-normal text-muted-foreground">{unavailable ?? SELECT_LINES}</ContextMenuLabel>}
        </ContextMenuContent>
      </ContextMenu>
      <SelectionOffer accepts={(cited) => cited.destination === destination} add={destination} label={ADD_TO_CHAT} icon={MessageSquarePlusIcon} />
    </>
  )
}

function FilePane({ app, revision, file }: { app: string; revision: string; file: SourceFile }) {
  const { text } = file
  return (
    <section className="flex min-w-0 flex-col gap-2" aria-label={file.path}>
      <p className="flex flex-wrap items-baseline gap-x-2 text-xs text-muted-foreground">
        <code className="font-mono break-all text-foreground" data-testid="source-path">{file.path}</code>
        <span>{byteSize(file.bytes)}</span>
      </p>
      {text === null ? (
        <EmptyState data-testid="source-omitted">{OMITTED[file.omitted ?? "binary"]}</EmptyState>
      ) : (
        <FileView app={app} revision={revision} file={{ ...file, text }} />
      )}
    </section>
  )
}

/** A notice that what the address names is missing, with a way to what the tab shows by default. */
function Missing({ children, action, go }: { children: string; action: string; go: () => void }) {
  return (
    <Notice tone="warning" role="alert" data-testid="source-missing" action={<Button variant="link" size="xs" className="h-auto p-0 pointer-coarse:min-h-11" onClick={go}>{action}</Button>}>
      {children}
    </Notice>
  )
}

/** Every file of one of the app's revisions, the active one unless the address names another: a tree, and the file
 * chosen in it, read-only. On a phone the tree comes first and the file under it. A revision or file the address names
 * that is not there is said to be missing rather than swapped for the default. */
export default function SourceSection({ app, revisions, active, address, show }: { app: string; revisions: AppRevision[]; active: string; address: AppSearch; show: (change: AppSearch) => void }) {
  const named = address.revision
  const missing = named !== undefined && !revisions.some((known) => known.revision === named)
  const revision = named ?? active
  const view = useAppSource(app, missing ? null : revision)
  const files = view.state === "ready" && !missing ? view.source.files : null
  const tree = useMemo(() => (files ? changeTree(files) : []), [files])
  const fallback = files?.find((known) => known.path === ENTRY) ?? files?.[0]
  const file = address.file === undefined ? fallback : files?.find((known) => known.path === address.file)
  return (
    <div className="flex flex-col gap-3" data-testid="app-source" data-revision={missing ? undefined : revision}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <Select value={missing ? "" : revision} onValueChange={(chosen) => show({ revision: chosen === active ? undefined : chosen })}>
          <SelectTrigger size="sm" aria-label={REVISION} className="font-mono pointer-coarse:min-h-11" data-testid="source-revision">
            <SelectValue placeholder={REVISION} />
          </SelectTrigger>
          <SelectContent>
            {revisions.map((known) => (
              <SelectItem key={known.revision} value={known.revision} className="font-mono">
                {revisionOption(known)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <span className="text-xs text-muted-foreground">{READ_ONLY}</span>
      </div>
      {missing && <Missing action={SHOW_ACTIVE} go={() => show({ revision: undefined, file: undefined })}>{noRevision(named)}</Missing>}
      {!missing && view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_SOURCE}</p>}
      {!missing && view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {files && (
        <div className="grid gap-3 md:grid-cols-[minmax(10rem,14rem)_minmax(0,1fr)]">
          <nav aria-label="Files" className="min-w-0 md:max-h-[70vh] md:overflow-y-auto">
            <ul data-testid="source-tree">
              {tree.map((node) => <SourceNode key={node.path} node={node} current={file?.path} pick={(path) => show({ file: path })} />)}
            </ul>
          </nav>
          {file ? (
            <FilePane app={app} revision={revision} file={file} />
          ) : (
            address.file !== undefined &&
            fallback && (
              <Missing action={showFile(fallback.path)} go={() => show({ file: undefined })}>
                {noFile(address.file, revision)}
              </Missing>
            )
          )}
        </div>
      )}
    </div>
  )
}
