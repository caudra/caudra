import "#web/workbench/workbench.css"

import { lazy, Suspense, useMemo, useRef, useState } from "react"
import { ChevronRightIcon, CopyIcon, FileIcon, FolderIcon, MessageSquarePlusIcon } from "lucide-react"
import { cn } from "cn"

import type { AppRevision, SourceFile } from "@/apps/api"
import { sourceContext } from "@/apps/source"
import { shortDigest } from "@/apps/text"
import type { Context } from "@/composer/draft"
import { useAppSource } from "@/headless/use-apps"
import { byteSize } from "@/chat/tools/output"
import { changeTree, type ChangeNode } from "#web/changes/tree"
import { CITE_KEYS, editorSelectionContext, type EditorSelection } from "#web/chat/cite-source"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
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
export const READ_ONLY = "Read-only. To change the app, use Edit in a session."
export const ADD_TO_CHAT = "Add to chat"
export const COPY = "Copy"
export const SELECT_LINES = "Select lines to add them to the chat."
const ENTRY = "app.ts"
const ROW = "flex min-h-8 w-full min-w-0 items-center gap-1.5 rounded-md px-2 text-left text-sm hover:bg-accent hover:text-accent-foreground pointer-coarse:min-h-11"

export function revisionOption(revision: AppRevision): string {
  return revision.active ? `${shortDigest(revision.revision)} (active)` : shortDigest(revision.revision)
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

/** One file, read-only, whose selected lines a right click adds to the chat or copies. A touch screen keeps its own
 * selection gestures, and the chat's Cite offer over the selection takes the place of the menu. */
function FileView({ app, revision, file }: { app: string; revision: string; file: SourceFile & { text: string } }) {
  const box = useRef<HTMLDivElement>(null)
  const coarse = useCoarsePointer()
  const { add, unavailable } = useAddAppContext()
  const [picked, setPicked] = useState<Context | null>(null)
  const cite = (lines: EditorSelection) => sourceContext(app, revision, file.path, lines)
  return (
    <ContextMenu onOpenChange={(open) => open && box.current && setPicked(editorSelectionContext(box.current))}>
      <ContextMenuTrigger asChild disabled={coarse}>
        <div ref={box} className="workbench flex h-[70vh] min-h-80 flex-col overflow-hidden rounded-md border" data-testid="source-editor">
          <Suspense fallback={<p role="status" className="p-3 text-sm text-muted-foreground">{LOADING_SOURCE}</p>}>
            <CodeEditor path={file.path} value={file.text} line={1} reveal={0} cite={cite} />
          </Suspense>
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent className="max-w-72">
        <ContextMenuItem disabled={!picked || !add} onSelect={() => picked && add?.(picked)} data-testid="source-add-to-chat">
          <MessageSquarePlusIcon />
          {ADD_TO_CHAT}
          <ContextMenuShortcut>{CITE_KEYS}</ContextMenuShortcut>
        </ContextMenuItem>
        <ContextMenuItem disabled={!picked} onSelect={() => picked && copy(picked.text, picked.label)}>
          <CopyIcon />
          {COPY}
        </ContextMenuItem>
        {(!picked || unavailable) && <ContextMenuLabel className="text-xs font-normal text-muted-foreground">{unavailable ?? SELECT_LINES}</ContextMenuLabel>}
      </ContextMenuContent>
    </ContextMenu>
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
        <EmptyState data-testid="source-omitted">{file.omitted === "binary" ? NOT_TEXT : TOO_LARGE}</EmptyState>
      ) : (
        <FileView app={app} revision={revision} file={{ ...file, text }} />
      )}
    </section>
  )
}

/** Every file of one of the app's revisions, the active one unless the address names another: a tree, and the file
 * chosen in it, read-only. On a phone the tree comes first and the file under it. */
export default function SourceSection({ app, revisions, active, address, show }: { app: string; revisions: AppRevision[]; active: string; address: AppSearch; show: (change: AppSearch) => void }) {
  const revision = revisions.some((known) => known.revision === address.revision) ? address.revision! : active
  const view = useAppSource(app, revision)
  const files = view.state === "ready" ? view.source.files : null
  const tree = useMemo(() => (files ? changeTree(files) : []), [files])
  const file = files?.find((known) => known.path === address.file) ?? files?.find((known) => known.path === ENTRY) ?? files?.[0]
  return (
    <div className="flex flex-col gap-3" data-testid="app-source" data-revision={revision}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <Select value={revision} onValueChange={(chosen) => show({ revision: chosen === active ? undefined : chosen })}>
          <SelectTrigger size="sm" aria-label={REVISION} className="font-mono pointer-coarse:min-h-11" data-testid="source-revision">
            <SelectValue />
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
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_SOURCE}</p>}
      {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {files && (
        <div className="grid gap-3 md:grid-cols-[minmax(10rem,14rem)_minmax(0,1fr)]">
          <nav aria-label="Files" className="min-w-0 md:max-h-[70vh] md:overflow-y-auto">
            <ul data-testid="source-tree">
              {tree.map((node) => <SourceNode key={node.path} node={node} current={file?.path} pick={(path) => show({ file: path })} />)}
            </ul>
          </nav>
          {file && <FilePane app={app} revision={revision} file={file} />}
        </div>
      )}
    </div>
  )
}
