import { useContext, useEffect, useLayoutEffect, useState } from "react"
import { CopyIcon, FileIcon, GitCompareIcon } from "lucide-react"

import { NearRoot, useNear, useNearOf } from "#web/chat/near"
import { useMountTurn } from "#web/diff/mount-queue"
import { DiffPending } from "#web/diff/pending"
import { diffHeight } from "#web/diff/sizes"
import { FileTypeIcon } from "#web/components/file-icon"
import { ContextMenuContent, ContextMenuItem, ContextMenuSeparator } from "#web/components/ui/context-menu"
import { LazyContextMenu } from "#web/components/ui/lazy-context-menu"
import { copy } from "#web/lib/clipboard"
import { language } from "#web/workbench/language"
import { COMPARE_TITLES, CompareItems } from "../compare-selection"
import { DiffBody, preloadBinaryDiff, useFileDiff } from "../diff-body"
import type { Worktree } from "@/projects/api"
import { worktreeFile } from "@/sessions/source"
import type { DiffQuery, RangeFiles } from "@/workbench/schema"
import type { Client } from "./commit-detail"
import { changeTitle, STATUS_NAMES, toggled } from "./model"
import { Action, Chevron, StatusLetter } from "./parts"
import { NOT_IN_WORKTREE } from "./working-tree"
import type { FileCommands } from "./graph/actions"
import { FileStats } from "./graph-tab/detail"

/** How far outside the view, in pixels, a file's diff and syntax start loading and its header
 * draws its counts and buttons, ahead of `NEAR_MARGIN`, where its diff draws. */
const READ_MARGIN_PX = 1500
/** Lines of context a diff shows around its changes. */
const CONTEXT_LINES = 6

export type ChangedFile = RangeFiles["files"][number]
export type RowCommands = Pick<FileCommands, "present" | "openFile" | "openChanges"> & Partial<Pick<FileCommands, "compareAt">>

type ChangesetFilesProps = {
  files: readonly ChangedFile[]
  client: Client
  /** The worktree the files are of. */
  worktree: Worktree
  /** The diff each file's section reads. */
  query: (file: ChangedFile) => DiffQuery
  commands: RowCommands
  /** Reads each diff shown again when it changes, for a side in the working tree. */
  refresh?: string
}

/** Every changed file's diff, stacked, each folding away under its header. A
 * `NearRoot` above it names the scroller they load as they near. */
export function ChangesetFiles({ files, client, worktree, query, commands, refresh }: ChangesetFilesProps) {
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set())
  return files.map(file => <FileSection key={file.path} file={file} client={client} worktree={worktree} query={query(file)} commands={commands} refresh={refresh}
    open={!closed.has(file.path)} toggle={() => setClosed(previous => toggled(previous, file.path))} />)
}

/** The height a file's diff holds until it draws: its changed lines and their context. */
export const placeholderHeight = (file: ChangedFile) => diffHeight((file.stats?.additions ?? 0) + (file.stats?.deletions ?? 0) + 2 * CONTEXT_LINES)

type FileSectionProps = { file: ChangedFile; client: Client; worktree: Worktree; query: DiffQuery; commands: RowCommands; refresh: string | undefined; open: boolean; toggle: () => void }

/** A changed file under a header that folds it away. Its diff is read once
 * it nears the view and drawn once nearer, in its turn among the files
 * that came near together, and stays drawn. */
function FileSection({ file, client, worktree, query, commands, refresh, open, toggle }: FileSectionProps) {
  const { ref, element, near: approaching } = useNear<HTMLElement>(`${READ_MARGIN_PX}px`)
  const near = useNearOf(element)
  const root = useContext(NearRoot)
  const [approached, setApproached] = useState(false)
  const [seen, setSeen] = useState(false)
  if (approaching && !approached) setApproached(true)
  useLayoutEffect(() => { if (element && withinView(element, root, READ_MARGIN_PX)) setApproached(true) }, [element, root])
  if (near && !seen) setSeen(true)
  const read = approached && open
  const diff = useFileDiff(client, read ? query : null, refresh)
  useEffect(() => { if (read) void language(file.path) }, [read, file.path])
  useEffect(() => preloadBinaryDiff(diff), [diff])
  const drawn = useMountTurn(element, seen && open && diff.kind !== "loading")
  const reserve = placeholderHeight(file)
  return <section ref={ref} aria-label={changeTitle(file)} className="border-b">
    <FileRow file={file} open={open} toggle={toggle} commands={commands} full={approached} />
    {open && <div className="flex flex-col [content-visibility:auto]" style={{ containIntrinsicHeight: `auto ${reserve}px`, minHeight: drawn ? undefined : reserve }}>
      {drawn ? <DiffBody path={file.path} diff={diff} origin={{ client, query, file: worktreeFile(worktree, file.path) }} fit reserve={reserve} /> : seen && <DiffPending reserve={reserve} />}
    </div>}
  </section>
}

/** Whether `element` lies within `margin` pixels of the part of `root`, or of the window, in view. */
function withinView(element: Element, root: Element | null, margin: number) {
  const box = element.getBoundingClientRect()
  const view = root?.getBoundingClientRect() ?? { top: 0, bottom: innerHeight }
  return box.bottom >= view.top - margin && box.top <= view.bottom + margin
}

/** A file's header. Until it is `full`, far from the view, it leaves out its counts and buttons,
 * so a changeset of many files opens without drawing them all. */
export function FileRow({ file, open, toggle, commands, full }: { file: ChangedFile; open: boolean; toggle: () => void; commands: RowCommands; full: boolean }) {
  return <LazyContextMenu content={<ContextMenuContent className="w-52">
    <ContextMenuItem onSelect={() => commands.openChanges(file, { keep: true })}><GitCompareIcon />Open Changes</ContextMenuItem>
    <ContextMenuItem disabled={!commands.present(file.path)} onSelect={() => commands.openFile(file.path)}><FileIcon />Open File</ContextMenuItem>
    <ContextMenuSeparator />
    <ContextMenuItem onSelect={() => copy(file.path, "Path")}><CopyIcon />Copy Path</ContextMenuItem>
    {commands.compareAt && file.status !== "D" && <>
      <ContextMenuSeparator />
      <CompareItems target={commands.compareAt(file.path)} kind="context" labels={COMPARE_TITLES} />
    </>}
  </ContextMenuContent>}>
    <div className="group/row sticky top-0 z-10 flex h-8 items-center gap-1.5 border-b bg-background pr-2 pl-1 text-[13px]">
      <button aria-expanded={open} title={changeTitle(file)} onClick={toggle} className="flex h-full min-w-0 flex-1 items-center gap-1.5 text-left">
        <Chevron open={open} />
        <FileTypeIcon path={file.path} />
        <span className="min-w-0 truncate font-mono text-xs">{changeTitle(file)}</span>
      </button>
      <span className="shrink-0 text-xs text-muted-foreground">{STATUS_NAMES[file.status]}</span>
      {full && <>
        <FileStats stats={file.stats} />
        <StatusLetter status={file.status} />
        <Action label="Open File" reason={commands.present(file.path) ? null : NOT_IN_WORKTREE} onClick={() => commands.openFile(file.path)}><FileIcon /></Action>
        <Action label="Open Changes" onClick={() => commands.openChanges(file, { keep: true })}><GitCompareIcon /></Action>
      </>}
    </div>
  </LazyContextMenu>
}
