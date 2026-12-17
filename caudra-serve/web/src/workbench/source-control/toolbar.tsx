import { useState } from "react"
import { cn } from "cn"
import {
  ArchiveIcon, ArchiveRestoreIcon, ArrowDownIcon, ArrowDownUpIcon, ArrowUpIcon, CheckIcon, ChevronDownIcon, CloudDownloadIcon, CloudUploadIcon,
  GitCompareArrowsIcon, GitGraphIcon, KanbanIcon, MoreHorizontalIcon, RefreshCwIcon, Trash2Icon, TriangleAlertIcon, type LucideIcon,
} from "lucide-react"

import { Button } from "#web/components/ui/button"
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuSub, DropdownMenuSubContent,
  DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useClock } from "#web/hooks/use-now"
import type { workbenchClient } from "@/workbench/client"
import type { ActionDialog } from "../dialogs"
import type { Stash, StashRequest } from "@/workbench/schema"
import { viewLabel, ViewIcon } from "./file-view"
import { fetchedText } from "./graph/format"
import { SYNC_BLOCKED, syncLabel, type Sync } from "./model"
import { useStashes, type GitRunner, type RemoteActions } from "./use-git"

export const SYNC = "Sync"
export const COMPARE_BRANCHES = "Compare Branches…"

type RemoteProps = { git: GitRunner; sync: Sync; actions: RemoteActions; remotes: readonly string[]; confirm: (dialog: ActionDialog) => void }

/** Fetch All Remotes, then a fetch of each remote. */
export function FetchItems({ remotes, actions, disabled }: { remotes: readonly string[]; actions: RemoteActions; disabled: boolean }) {
  return <>
    <DropdownMenuItem disabled={disabled} onSelect={() => { void actions.fetchRemotes() }}><CloudDownloadIcon />Fetch All Remotes</DropdownMenuItem>
    {remotes.map(remote => <DropdownMenuItem key={remote} disabled={disabled} onSelect={() => { void actions.fetchRemote(remote) }}><CloudDownloadIcon /><span className="truncate">Fetch {remote}</span></DropdownMenuItem>)}
  </>
}

/** When the repository last fetched, as text and the absolute time, kept
 * current by the minute, and drawing again only when its text changes. `null` before the first fetch. */
export function useFetched(fetchedAt: number | null): { text: string; time: string } | null {
  const text = useClock(now => fetchedAt === null ? null : fetchedText(fetchedAt, now))
  return fetchedAt === null || text === null ? null : { text, time: new Date(fetchedAt * 1000).toLocaleString() }
}

/** When the repository last fetched, as a note that alone draws again as the minutes pass. */
export function FetchedNote({ fetchedAt, className }: { fetchedAt: number | null; className?: string }) {
  const fetched = useFetched(fetchedAt)
  return fetched && <span className={cn("truncate text-xs text-muted-foreground", className)} title={fetched.time}>{fetched.text}</span>
}

/** Fetch, pull, push and refresh in one menu, with a fetch of each remote where there is more than one. Its icon spins while `busy`. */
export function SyncMenu({ actions, remotes, busy, fetchedAt, refresh }: { actions: RemoteActions; remotes: readonly string[]; busy: boolean; fetchedAt: number | null; refresh: () => void }) {
  const fetched = useFetched(fetchedAt)
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button variant="ghost" size="icon-xs" className="rounded-sm pointer-coarse:size-11" aria-label={SYNC} title={SYNC}><ArrowDownUpIcon className={cn(busy && "animate-pulse motion-reduce:animate-none")} /></Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-56">
      <DropdownMenuItem disabled={busy} onSelect={() => { void actions.fetch() }}><CloudDownloadIcon />Fetch{fetched && <span className="ml-auto truncate text-xs text-muted-foreground" title={fetched.time}>{fetched.text}</span>}</DropdownMenuItem>
      {remotes.length > 1 && <FetchItems remotes={remotes} actions={actions} disabled={busy} />}
      <DropdownMenuItem disabled={busy} onSelect={() => { void actions.pull() }}><ArrowDownIcon />Pull</DropdownMenuItem>
      <DropdownMenuItem disabled={busy} onSelect={() => { void actions.push() }}><ArrowUpIcon />Push</DropdownMenuItem>
      <DropdownMenuSeparator />
      <DropdownMenuItem disabled={busy} onSelect={refresh}><RefreshCwIcon />Refresh</DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
}

/** Pull, push, force push and fetch, each off when the branch's state rules
 * it out, and with more than one remote, a fetch of each or all. */
function RemoteItems({ git, sync, actions, remotes, confirm }: RemoteProps) {
  const remote = sync.kind === "sync" || sync.kind === "fetch"
  const idle = !git.running
  return <>
    <DropdownMenuItem disabled={!idle || !remote} onSelect={() => { void actions.pull() }}><ArrowDownIcon />Pull</DropdownMenuItem>
    <DropdownMenuItem disabled={!idle || !remote} onSelect={() => { void actions.pull(true) }}><ArrowDownIcon />Pull (Rebase)</DropdownMenuItem>
    <DropdownMenuItem disabled={!idle || !(remote || sync.kind === "publish")} onSelect={() => { void actions.push() }}>{sync.kind === "publish" ? <><CloudUploadIcon />Publish Branch</> : <><ArrowUpIcon />Push</>}</DropdownMenuItem>
    <DropdownMenuItem disabled={!idle || !remote} variant="destructive" onSelect={() => confirm({
      title: "Force push?", description: "Your branch replaces the remote one, unless someone pushed to it since you last fetched. Commits only the remote has are lost.", action: "Force Push", destructive: true,
      run: async () => { await actions.push(true) },
    })}><TriangleAlertIcon />Force Push…</DropdownMenuItem>
    <DropdownMenuItem disabled={!idle || sync.kind === "no-remote" || sync.kind === "loading"} onSelect={() => { void actions.fetch() }}><CloudDownloadIcon />Fetch</DropdownMenuItem>
    {remotes.length > 1 && <FetchItems remotes={remotes} actions={actions} disabled={!idle} />}
  </>
}

/** The branch's one remote action: publish, synchronize, or fetch, beside a
 * menu of the others. */
export function SyncButton(props: RemoteProps) {
  const { sync, git: { running }, actions } = props
  const blocked = SYNC_BLOCKED[sync.kind]
  const label = syncLabel(sync)
  return <span className="inline-flex">
    <Tooltip>
      <TooltipTrigger asChild>
        <span className="inline-flex" tabIndex={blocked ? 0 : undefined}>
          <Button variant="ghost" size="xs" className="rounded-sm rounded-r-none" aria-label={label} disabled={!!blocked || !!running} onClick={() => { void actions.sync() }}>
            {sync.kind === "publish" ? <CloudUploadIcon /> : <RefreshCwIcon className={cn(running && "animate-spin")} />}
            {sync.kind === "sync" && <span className="flex items-center tabular-nums">{sync.behind}<ArrowDownIcon className="size-3" />{sync.ahead}<ArrowUpIcon className="size-3" /></span>}
          </Button>
        </span>
      </TooltipTrigger>
      <TooltipContent>{running ? `${running}…` : blocked ?? label}</TooltipContent>
    </Tooltip>
    <DropdownMenu>
      <DropdownMenuTrigger asChild><Button variant="ghost" size="icon-xs" className="w-4 rounded-sm rounded-l-none" aria-label="More Sync Actions"><ChevronDownIcon /></Button></DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-48"><RemoteItems {...props} /></DropdownMenuContent>
    </DropdownMenu>
  </span>
}

type MoreMenuProps = {
  client: ReturnType<typeof workbenchClient>
  git: GitRunner
  sync: Sync
  actions: RemoteActions
  remotes: readonly string[]
  tree: boolean
  setTree: (tree: boolean) => void
  confirm: (dialog: ActionDialog) => void
  openGraph: () => void
  openBoard: () => void
  /** Opens Compare Branches, null until the refs are read. */
  compareBranches: (() => void) | null
  /** What connected services offer here, such as finding an issue or publishing the repository. */
  services: MenuCommand[]
}

export type MenuCommand = { label: string; icon: LucideIcon; title?: string; onSelect: () => void }

/** Pull, push, fetch and stash commands, the graph tab, Compare Branches, how the changes show, and the services' commands. */
export function MoreMenu({ client, git, sync, actions, remotes, tree, setTree, confirm, openGraph, openBoard, compareBranches, services }: MoreMenuProps) {
  const [open, setOpen] = useState(false)
  const stashes = useStashes(client, open, git.generation)
  const idle = !git.running
  const stash = (label: string, request: StashRequest) => confirm({
    title: label, description: "Type a message for the stash, or leave it empty for Git's own.", action: "Stash", note: "Stash message",
    run: async (_, message) => { await git.run(label, () => client.stash({ ...request, ...message.trim() ? { message: message.trim() } : {} })) },
  })
  const name = (entry: Stash) => `stash@{${entry.index}}`
  const apply = (entry: Stash) => git.run(`Apply ${name(entry)}`, () => client.stashApply(entry))
  const pop = (entry: Stash) => git.run(`Pop ${name(entry)}`, () => client.stashPop(entry))
  const drop = (entry: Stash) => confirm({
    title: `Drop ${name(entry)}?`, description: `${entry.message} will be deleted. This cannot be undone.`, action: "Drop", destructive: true,
    run: async () => { await git.run(`Drop ${name(entry)}`, () => client.stashDrop(entry)) },
  })
  const pick = (label: string, Icon: LucideIcon, act: (entry: Stash) => unknown) => <DropdownMenuSub>
    <DropdownMenuSubTrigger disabled={!idle || !stashes?.length}><Icon />{label}</DropdownMenuSubTrigger>
    <DropdownMenuSubContent className="max-w-80">
      {stashes?.map(entry => <DropdownMenuItem key={entry.id} onSelect={() => { void act(entry) }}><span className="truncate">#{entry.index}: {entry.message}</span></DropdownMenuItem>)}
    </DropdownMenuSubContent>
  </DropdownMenuSub>
  const latest = stashes?.[0]
  return <DropdownMenu open={open} onOpenChange={setOpen}>
    <DropdownMenuTrigger asChild><Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="More Actions…"><MoreHorizontalIcon /></Button></DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-56">
      <RemoteItems git={git} sync={sync} actions={actions} remotes={remotes} confirm={confirm} />
      <DropdownMenuSeparator />
      <DropdownMenuSub>
        <DropdownMenuSubTrigger disabled={!idle}><ArchiveIcon />Stash</DropdownMenuSubTrigger>
        <DropdownMenuSubContent className="w-56">
          <DropdownMenuItem onSelect={() => stash("Stash", {})}><ArchiveIcon />Stash</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => stash("Stash (Include Untracked)", { include_untracked: true })}><ArchiveIcon />Stash (Include Untracked)</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => stash("Stash Staged", { staged_only: true })}><ArchiveIcon />Stash Staged</DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem disabled={!latest} onSelect={() => { if (latest) void apply(latest) }}><CheckIcon />Apply Latest Stash</DropdownMenuItem>
          {pick("Apply Stash", CheckIcon, apply)}
          <DropdownMenuItem disabled={!latest} onSelect={() => { if (latest) void pop(latest) }}><ArchiveRestoreIcon />Pop Latest Stash</DropdownMenuItem>
          {pick("Pop Stash", ArchiveRestoreIcon, pop)}
          {pick("Drop Stash…", Trash2Icon, drop)}
        </DropdownMenuSubContent>
      </DropdownMenuSub>
      <DropdownMenuSeparator />
      <DropdownMenuItem onSelect={openGraph}><GitGraphIcon />Open Graph</DropdownMenuItem>
      <DropdownMenuItem disabled={!compareBranches} onSelect={() => compareBranches?.()}><GitCompareArrowsIcon />{COMPARE_BRANCHES}</DropdownMenuItem>
      <DropdownMenuItem onSelect={openBoard}><KanbanIcon />Open Board</DropdownMenuItem>
      <DropdownMenuItem onSelect={() => setTree(!tree)}><ViewIcon tree={tree} />{viewLabel(tree)}</DropdownMenuItem>
      {services.length > 0 && <DropdownMenuSeparator />}
      {services.map(({ label, icon: Icon, title, onSelect }) => <DropdownMenuItem key={label} title={title} onSelect={onSelect}><Icon />{label}</DropdownMenuItem>)}
    </DropdownMenuContent>
  </DropdownMenu>
}
