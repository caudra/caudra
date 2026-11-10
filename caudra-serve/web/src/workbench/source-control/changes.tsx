import { useState } from "react"
import { cn } from "cn"
import { CheckIcon, FileIcon, FolderIcon, GitBranchIcon, MinusIcon, PlusIcon, RefreshCwIcon, Undo2Icon } from "lucide-react"
import { toast } from "sonner"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from "@/components/ui/context-menu"
import { copyText } from "@/lib/clipboard"
import { WorkbenchDialog, type ActionDialog } from "../dialogs"
import type { HostedWorkbench } from "../editors"
import { dirty } from "../model"
import { useOpenInTab } from "../open"
import type { GitRefs } from "../schema"
import { worktreeRefOf } from "../use-worktree"
import { BranchPicker } from "./branch-picker"
import { CommitBox, type CommitMode } from "./commit-box"
import { changeRows, commitBlocker, groupEntries, GROUPS, STATUS_NAMES, syncState, type ChangeRow, type GroupKey } from "./model"
import { Action, Chevron, ON_HOVER, Section, StatusLetter } from "./parts"
import { MoreMenu, SyncButton } from "./toolbar"
import { joined, remoteActions, type GitRunner } from "./use-git"

const MAX_PATHS = 1000
const INDENT = 8
const VIEW_KEY = "caudra-scm-view"
const ROW = "group/row flex min-h-[22px] items-center pr-1 hover:bg-accent focus-within:bg-accent"

type Operation = "stage" | "unstage" | "discard"

/** The branch, the commit box and the changed files in Merge Changes,
 * Staged Changes and Changes. A click opens a file's diff in the preview tab,
 * a double click keeps it open. */
export function ChangesSection({ hosted, git, refs, open, toggle, className }: { hosted: HostedWorkbench; git: GitRunner; refs: GitRefs | null; open: boolean; toggle: () => void; className?: string }) {
  const { worktree, workbench, client } = hosted
  const status = workbench.status
  const openInTab = useOpenInTab()
  const [message, setMessage] = useState("")
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [picking, setPicking] = useState(false)
  const [tree, setTreeState] = useState(() => localStorage.getItem(VIEW_KEY) === "tree")
  const [collapsed, setCollapsed] = useState<ReadonlySet<GroupKey>>(new Set())
  const [closed, setClosed] = useState<Partial<Record<GroupKey, ReadonlySet<string>>>>({})
  const sync = syncState(refs)
  const actions = remoteActions(client, git.run, sync)
  const branch = refs?.current ?? status?.branch ?? null
  const blocked = commitBlocker(status, message, git.running)
  const amendBlocked = commitBlocker(status, message, git.running, true)
  const setTree = (next: boolean) => { localStorage.setItem(VIEW_KEY, next ? "tree" : "list"); setTreeState(next) }
  const mutate = (label: string, operation: Operation, paths: string[]) => git.run(label, async () => {
    for (let offset = 0; offset < paths.length; offset += MAX_PATHS) await client[operation](paths.slice(offset, offset + MAX_PATHS))
  }, new Set(paths))
  const discard = (paths: string[]) => setDialog({
    title: "Discard changes from disk?", description: `Discard changes to ${paths.length === 1 ? paths[0] : `${paths.length} files`}. Tracked files return to their staged contents. Untracked files are deleted. This cannot be undone.`, action: "Discard", destructive: true,
    run: async () => { await mutate("Discard", "discard", paths) },
  })
  const commit = async (mode: CommitMode) => {
    const committed = await git.run(mode === "amend" ? "Commit (Amend)" : mode === "push" ? "Commit & Push" : "Commit", async () => {
      const result = await client.commit(message, mode === "amend")
      return mode === "push" ? joined(result, await client.push(sync.kind === "publish" ? { set_upstream: true } : {})) : result
    })
    if (committed) setMessage("")
  }
  const undo = () => setDialog({
    title: "Undo last commit?", description: "The last commit is taken back and its changes return to Staged Changes. Its message returns to the commit box.", action: "Undo Commit",
    run: async () => {
      await git.run("Undo Last Commit", async () => {
        const result = await client.undoCommit()
        setMessage([result.commit.summary, result.commit.body].filter(Boolean).join("\n\n"))
        if (result.pushed) toast.warning("The undone commit was already pushed. Its remote branch still has it, so the next push must be a force push.")
        return result
      })
    },
  })
  const choose = (choice: { kind: "create" | "switch"; name: string }) => {
    if (choice.kind === "switch") { void git.run(`Switch to ${choice.name}`, () => client.switchBranch(choice.name)); return }
    const create = (name: string) => git.run(`Create branch ${name}`, () => client.createBranch(name)).then(() => undefined)
    if (choice.name) void create(choice.name)
    else setDialog({ title: "Create branch", description: "The new branch starts at the current commit, and becomes the checked-out branch.", action: "Create Branch", initial: "", label: "Branch name", run: create })
  }
  const drafts = Object.values(workbench.documents).some(dirty)
  return <Section title="Changes" open={open} toggle={toggle} className={className} actions={<>
    <Action label="Commit" reason={blocked} onClick={() => { void commit("commit") }}><CheckIcon /></Action>
    <Action label="Refresh" disabled={!!git.running} onClick={() => { void git.run("Refresh", async () => { await workbench.refresh() }) }}><RefreshCwIcon /></Action>
    <MoreMenu client={client} git={git} sync={sync} actions={actions} tree={tree} setTree={setTree} confirm={setDialog} />
  </>}>
    <div className="min-h-0 flex-1 overflow-auto overscroll-contain" data-testid="workbench-changes">
      <div className="flex min-h-7 items-center gap-1 px-2">
        <Button variant="ghost" size="xs" className="min-w-0 justify-start rounded-sm font-normal" aria-label={`Branch ${branch ?? "detached HEAD"}, switch branch`} disabled={!!git.running} onClick={() => setPicking(true)}>
          <GitBranchIcon /><span className="truncate">{branch ?? "Detached HEAD"}</span>
        </Button>
        <span className="flex-1" />
        {git.running && <span role="status" className="truncate text-xs text-muted-foreground">{git.running}…</span>}
        <SyncButton sync={sync} running={git.running} actions={actions} />
      </div>
      <CommitBox message={message} setMessage={setMessage} branch={branch} blocked={blocked} amendBlocked={amendBlocked} commit={mode => { void commit(mode) }}
        undoBlocked={git.running ? `Wait for ${git.running} to finish` : null} undo={undo} />
      {drafts && <p className="px-2 pb-2 text-xs text-muted-foreground">Unsaved editor drafts are not included. Stage reads files from disk.</p>}
      {status?.truncated && <p className="wb-empty">Status is truncated. Group actions affect only the files shown.</p>}
      {!status && <p className="wb-empty">Loading changes…</p>}
      {status && GROUPS.map(({ key, label }) => {
        const entries = groupEntries(status, key)
        if (key !== "unstaged" && entries.length === 0) return null
        const shown = !collapsed.has(key)
        const paths = entries.map(entry => entry.path)
        const toggleGroup = () => setCollapsed(previous => { const next = new Set(previous); if (!next.delete(key)) next.add(key); return next })
        const toggleFolder = (path: string) => setClosed(previous => { const next = new Set(previous[key]); if (!next.delete(path)) next.add(path); return { ...previous, [key]: next } })
        return <section key={key} aria-label={label}>
          <div className={ROW}>
            <button aria-expanded={shown} className="flex h-full min-w-0 flex-1 items-center gap-0.5 text-left text-xs font-semibold" onClick={toggleGroup}><Chevron open={shown} /><span className="truncate">{label}</span></button>
            <span className={ON_HOVER}>
              {key === "unstaged" && <Action label="Discard All Changes" disabled={!!git.running || entries.length === 0} onClick={() => discard(paths)}><Undo2Icon /></Action>}
              {key === "staged"
                ? <Action label="Unstage All Changes" disabled={!!git.running} onClick={() => { void mutate("Unstage", "unstage", paths) }}><MinusIcon /></Action>
                : <Action label={`Stage All ${label}`} disabled={!!git.running || entries.length === 0} onClick={() => { void mutate("Stage", "stage", paths) }}><PlusIcon /></Action>}
            </span>
            <Badge variant="secondary" className="ml-1 h-4 min-w-4 rounded-full px-1 text-[10px] tabular-nums">{entries.length}</Badge>
          </div>
          {shown && changeRows(entries, tree, closed[key] ?? new Set()).map(row => <ChangeItem key={`${row.kind}:${row.path}`} row={row} group={key} busy={!!git.running}
            open={(pin = false) => openInTab.diff(worktreeRefOf(worktree), row.path, key === "staged" ? "staged" : "working", { pin })}
            openFile={() => openInTab.file(worktreeRefOf(worktree), row.path)}
            toggle={() => toggleFolder(row.path)}
            stage={() => { void mutate(key === "staged" ? "Unstage" : "Stage", key === "staged" ? "unstage" : "stage", row.kind === "file" ? [row.path] : row.paths) }}
            discard={() => discard(row.kind === "file" ? [row.path] : row.paths)} />)}
        </section>
      })}
    </div>
    {git.output && <div className="max-h-48 shrink-0 overflow-auto border-t p-2">
      <div className="flex items-center justify-between text-xs"><span>{git.output.title}</span><button className="wb-action" onClick={() => git.setOutput(null)}>Dismiss</button></div>
      <pre role={git.output.failed ? "alert" : "status"} className={cn("text-xs break-all whitespace-pre-wrap", git.output.failed && "text-destructive")}>{git.output.text}</pre>
    </div>}
    {picking && <BranchPicker refs={refs} close={() => setPicking(false)} choose={choose} />}
    {dialog && <WorkbenchDialog action={dialog} close={() => setDialog(null)} />}
  </Section>
}

type ChangeItemProps = {
  row: ChangeRow
  group: GroupKey
  busy: boolean
  open: (pin?: boolean) => void
  openFile: () => void
  toggle: () => void
  stage: () => void
  discard: () => void
}

function ChangeItem({ row, group, busy, open, openFile, toggle, stage, discard }: ChangeItemProps) {
  const staged = group === "staged"
  const stageLabel = `${staged ? "Unstage" : "Stage"} ${row.path}`
  const discardable = group === "unstaged"
  const file = row.kind === "file"
  const missing = file && row.status === "D"
  const copy = () => { void copyText(row.path).then(() => toast("Path copied")).catch(() => toast.error("Could not copy the path")) }
  return <ContextMenu>
    <ContextMenuTrigger asChild>
      <div className={ROW} style={{ paddingLeft: INDENT + row.depth * INDENT }}>
        {file
          ? <button className="flex h-full min-w-0 flex-1 items-center gap-1.5 text-left text-[13px]" aria-label={`Git status ${row.status} ${row.path}`} title={`${row.path} • ${STATUS_NAMES[row.status]}`} onClick={() => open()} onDoubleClick={() => open(true)}>
            <FileIcon className="size-4 shrink-0 text-muted-foreground" />
            <span className={cn("shrink-0 truncate", missing && "line-through")}>{row.name}</span>
            {row.directory && row.depth === 0 && <span className="min-w-0 truncate text-xs text-muted-foreground">{row.directory}</span>}
          </button>
          : <button aria-expanded={row.open} className="flex h-full min-w-0 flex-1 items-center gap-1 text-left text-[13px]" title={row.path} onClick={toggle}>
            <Chevron open={row.open} /><FolderIcon className="size-4 shrink-0 text-muted-foreground" /><span className="truncate">{row.name}</span>
          </button>}
        <span className={ON_HOVER}>
          {file && <Action label={`Open File ${row.path}`} disabled={missing} onClick={openFile}><FileIcon /></Action>}
          {discardable && <Action label={`Discard ${row.path}`} disabled={busy} onClick={discard}><Undo2Icon /></Action>}
          <Action label={stageLabel} disabled={busy} onClick={stage}>{staged ? <MinusIcon /> : <PlusIcon />}</Action>
        </span>
        {file && <StatusLetter status={row.status} />}
      </div>
    </ContextMenuTrigger>
    <ContextMenuContent className="w-48">
      {file && <ContextMenuItem onSelect={() => open(true)}>Open Changes</ContextMenuItem>}
      {file && <ContextMenuItem disabled={missing} onSelect={openFile}>Open File</ContextMenuItem>}
      {file && <ContextMenuSeparator />}
      <ContextMenuItem disabled={busy} onSelect={stage}>{staged ? "Unstage" : group === "conflicts" ? "Stage (Mark Resolved)" : "Stage"}</ContextMenuItem>
      {discardable && <ContextMenuItem disabled={busy} variant="destructive" onSelect={discard}>Discard Changes…</ContextMenuItem>}
      <ContextMenuSeparator />
      <ContextMenuItem onSelect={copy}>Copy Path</ContextMenuItem>
    </ContextMenuContent>
  </ContextMenu>
}
