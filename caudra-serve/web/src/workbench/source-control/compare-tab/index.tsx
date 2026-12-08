import { useEffect, useMemo, useState, type ReactNode } from "react"
import { cn } from "cn"
import { ArrowLeftIcon, ArrowLeftRightIcon, GitCommitHorizontalIcon, RefreshCwIcon } from "lucide-react"

import type { CompareSide, TabId, WorktreeTab } from "@/center/model"
import { NearRoot } from "#web/chat/near"
import { PageHeld } from "#web/diff/anchor"
import { Button } from "#web/components/ui/button"
import { useDebounced } from "#web/hooks/use-debounced"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import { MERGE_CONFLICTS, WorkbenchError } from "@/workbench/client"
import { choosesDirect, compareLabel, comparesHistory, sideName } from "@/workbench/compare"
import { SHORT_HASH } from "@/workbench/model"
import type { Comparison, DiffQuery, Mergeability, MergeStrategy, ResolvedSide } from "@/workbench/schema"
import { WorkbenchDialog, type ActionDialog } from "../../dialogs"
import type { HostedWorkbench } from "../../editors"
import { HostedTab } from "../../hosted-tab"
import { useOpenInTab } from "../../open"
import { worktreeRefOf } from "../../use-worktree"
import { RevisionPicker } from "../branch-picker"
import { ChangesetFiles, type ChangedFile, type RowCommands } from "../changeset-files"
import { CommitSummary } from "../commit-facts"
import { PageHold } from "../commit-tab/hold"
import { commitCount } from "../graph/format"
import { paint } from "../graph/lanes"
import { shownNote } from "../graph/row"
import { Action, GitOutputPanel } from "../parts"
import { useGitRunner, useRefs } from "../use-git"
import { useInWorktree } from "../working-tree"
import { CommitToCheck, MergeBanner } from "./banner"
import { CreateRequestAction } from "./create-request"
import { MergeActions, mergeDialog, mergePlan, type MergeInto } from "./merge"
import { useComparison, WORKING_REREAD_MS } from "./use-compare"

export const SINCE_MERGE_BASE = "Since merge base"
export const DIRECT = "Direct"
export const SWAP = "Swap Sides"
export const REFRESH = "Refresh"
export const OPEN_COMMIT = "Open Commit"
export const NO_FILES = "No files changed."
export const NO_COMMITS = "No commits."
export const NO_MERGE_BASE = "No common history. Switch to Direct to compare the two sides as they are."
export const SWITCH_TO_DIRECT = "Switch to Direct"
const PICKS = {
  base: { title: "Compare against", description: "Pick the base the changes are read against." },
  head: { title: "Compare", description: "Pick what to compare with the base." },
} as const
const FROM = [{ label: SINCE_MERGE_BASE, direct: false }, { label: DIRECT, direct: true }] as const
const CONFLICT = 409

type CompareTab = Extract<WorktreeTab, { kind: "compare" }>
type CompareTabProps = { id: TabId; tab: CompareTab }
type Role = keyof typeof PICKS
type Section = "commits" | "files"

/** Two revisions, the working tree, or folders in either, compared in a tab:
 * the commits one has that the other lacks, every changed file's diff, and
 * how merging them would go. */
export default function CompareTab(props: CompareTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <CompareView {...props} hosted={hosted} />}</HostedTab>
}

/** `side` at revision `rev`, the working tree when undefined, at the same folder. */
function atRevision(side: CompareSide, rev: string | undefined): CompareSide {
  return { ...rev === undefined ? {} : { rev }, ...side.path === undefined ? {} : { path: side.path } }
}

function changed({ direct: _, ...tab }: CompareTab, base: CompareSide, head: CompareSide, direct: boolean): CompareTab {
  return { ...tab, base, head, ...direct ? { direct: true as const } : {} }
}

/** How far the head and base went apart, as far as it was counted. */
function divergence({ ahead, behind }: Comparison): string | null {
  const parts = [ahead !== null && `${commitCount(ahead)} ahead`, behind !== null && `${commitCount(behind)} behind`].filter(Boolean)
  return parts.length === 0 ? null : parts.join(", ")
}

function CompareView({ id, tab, hosted }: CompareTabProps & { hosted: HostedWorkbench }) {
  const { client, workbench, worktree } = hosted
  const worktreeRef = worktreeRefOf(worktree)
  const openInTab = useOpenInTab(id)
  const { setPanel } = usePanel()
  const replace = useApp(state => state.replaceCenterTab)
  const git = useGitRunner(hosted)
  const refs = useRefs(client, workbench.batch, git.generation)
  const history = comparesHistory(tab)
  const choosing = choosesDirect(tab)
  const direct = choosing && !!tab.direct
  const working = tab.base.rev === undefined || tab.head.rev === undefined
  const [refreshed, setRefreshed] = useState(0)
  const sequence = useDebounced(working ? workbench.batch.sequence : 0, WORKING_REREAD_MS)
  const reread = `${workbench.batch.moved}:${git.generation}:${refreshed}:${sequence}`
  const loaded = useComparison(client, { base: tab.base.rev, head: tab.head.rev, base_path: tab.base.path, head_path: tab.head.path, direct }, reread)
  const comparison = loaded.kind === "ready" ? loaded.value : null
  const apart = comparison && divergence(comparison)
  const [picking, setPicking] = useState<Role | null>(null)
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [section, setSection] = useState<Section>("files")
  const shownSection = history ? section : "files"
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null)
  const [hold] = useState(() => new PageHold())
  useEffect(() => scroller ? hold.attach(scroller) : undefined, [scroller, hold])
  const files = comparison?.files ?? []
  const present = useInWorktree(workbench, useMemo(() => files.map(file => file.path), [files]))

  const update = (base: CompareSide, head: CompareSide, nextDirect: boolean) => replace(id, changed(tab, base, head, nextDirect))
  const pick = (role: Role, rev: string | undefined) => role === "base" ? update(atRevision(tab.base, rev), tab.head, !!tab.direct) : update(tab.base, atRevision(tab.head, rev), !!tab.direct)
  const label = compareLabel(tab)
  const base = comparison?.old_id ?? undefined
  const revision = comparison?.head?.id
  /** Two commits at the root, which read as a range of commits. */
  const range = history && base !== undefined && revision !== undefined ? { base, revision } : null
  const query = ({ path, from }: ChangedFile): DiffQuery => range ? { path, from, target: "range", ...range } : { path, from, target: "compare", base, revision }
  const commands: RowCommands = {
    present,
    openFile: (path, intent) => openInTab.reveal(worktreeRef, path, intent),
    openChanges: ({ path, from }, intent) => openInTab.diff(worktreeRef, path, range ? "range" : "compare",
      { ...intent, from, base, revision, label, ...range ? {} : { folders: { base: tab.base.path ?? "", head: tab.head.path ?? "" } } }),
    compareAt: path => ({ worktree: worktreeRef, path, kind: "file", ...revision === undefined ? {} : { rev: revision, revLabel: sideName(tab.head) } }),
  }
  const preview = (into: ResolvedSide, merged: ResolvedSide) => (file: { path: string; from?: string }) =>
    openInTab.mergePreview(worktreeRef, { path: file.path, ...file.from ? { from: file.from } : {}, base: into.id, head: merged.id, baseLabel: into.name, headLabel: merged.name })
  /** Shows Changes, with the first file the merge left conflicted in the merge editor. */
  const resolve = async () => {
    const conflicted = (await client.status().catch(() => null))?.conflicts[0]
    setPanel("changes")
    if (conflicted) openInTab.merge(worktreeRef, conflicted.path)
  }
  const merge = (plan: MergeInto, strategy: MergeStrategy) => setDialog({
    ...mergeDialog(plan, strategy, !!workbench.status && workbench.status.staged.length + workbench.status.unstaged.length > 0),
    run: async () => {
      let stopped = false
      const merged = await git.run(`Merge ${plan.from.name} into ${plan.into.branch}`, () =>
        client.merge({ revision: plan.from.id, name: plan.from.name, expected_branch: plan.into.branch, expected_head: plan.into.id, strategy }).catch((error: unknown) => {
          stopped = error instanceof WorkbenchError && error.status === CONFLICT && error.reason === MERGE_CONFLICTS
          throw error
        }))
      if (merged) setRefreshed(count => count + 1)
      if (stopped) await resolve()
    },
  })
  const mergeActions = (base: ResolvedSide, head: ResolvedSide) => ({ state }: { state: Mergeability["state"] }) => {
    const plan = refs && mergePlan(refs.current, base, head, state)
    return plan && <MergeActions plan={plan} busy={!!git.running} merge={merge}
      switchTo={branch => { void git.run(`Switch to ${branch}`, () => client.switchBranch(branch)) }} />
  }

  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-1 border-b px-2 py-1">
      <SidePicker role="base" side={tab.base} resolved={comparison?.base} open={() => setPicking("base")} />
      <ArrowLeftIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
      <SidePicker role="head" side={tab.head} resolved={comparison?.head} open={() => setPicking("head")} />
      <Action label={SWAP} onClick={() => update(tab.head, tab.base, !!tab.direct)}><ArrowLeftRightIcon /></Action>
      {choosing && <div role="group" aria-label="Compare from" className="flex items-center rounded-sm border">
        {FROM.map(option => <button key={option.label} aria-pressed={direct === option.direct}
          className="px-2 py-0.5 text-xs aria-pressed:bg-accent aria-pressed:font-medium pointer-coarse:min-h-11" onClick={() => update(tab.base, tab.head, option.direct)}>{option.label}</button>)}
      </div>}
      {apart && <span className="px-1 text-xs text-muted-foreground">{apart}</span>}
      <span className="flex-1" />
      {history && refs && comparison?.base && comparison.head && <CreateRequestAction hosted={hosted} git={git} refs={refs} base={comparison.base} head={comparison.head} />}
      <Action label={REFRESH} onClick={() => setRefreshed(count => count + 1)}><RefreshCwIcon /></Action>
    </div>
    {loaded.kind === "error" && <p role="alert" className="wb-error">{loaded.error}</p>}
    {history && comparison?.base && comparison.head && <MergeBanner client={client} base={comparison.base} head={comparison.head} reread={refreshed} preview={preview(comparison.base, comparison.head)} actions={mergeActions(comparison.base, comparison.head)} />}
    {tab.base.rev !== undefined && tab.head.rev === undefined && tab.base.path === undefined && tab.head.path === undefined && <CommitToCheck />}
    {comparison && history && <div role="tablist" aria-label="Comparison" className="flex shrink-0 items-center gap-1 border-b px-2 py-1 text-xs">
      <SectionTab selected={shownSection === "commits"} select={() => setSection("commits")}>Commits ({commitCount(comparison.ahead ?? comparison.commits.length)})</SectionTab>
      <SectionTab selected={shownSection === "files"} select={() => setSection("files")}>Files changed ({comparison.total.toLocaleString()})</SectionTab>
    </div>}
    <div ref={setScroller} className="min-h-0 flex-1 overflow-auto overscroll-contain [overflow-anchor:none]">
      {loaded.kind === "loading" && <p className="wb-empty">Loading comparison…</p>}
      {comparison && (shownSection === "commits"
        ? <CommitList comparison={comparison} open={commit => openInTab.commit(worktreeRef, commit)} />
        : <>
          <NearRoot.Provider value={scroller}>
            <PageHeld value={hold}>
              <ChangesetFiles key={`${comparison.old_id}:${comparison.head?.id}`} files={files} client={client} worktree={worktree} query={query} commands={commands} refresh={working ? reread : undefined} />
            </PageHeld>
          </NearRoot.Provider>
          {comparison.no_merge_base
            ? <div role="note" className="wb-empty flex flex-col items-center gap-2">
              <p>{NO_MERGE_BASE}</p>
              <Button variant="outline" size="xs" className="pointer-coarse:min-h-11" onClick={() => update(tab.base, tab.head, true)}>{SWITCH_TO_DIRECT}</Button>
            </div>
            : files.length === 0 && <p className="wb-empty">{NO_FILES}</p>}
          {comparison.truncated && <p role="note" className="px-3 py-2 text-xs text-muted-foreground">{shownNote(comparison)}</p>}
        </>)}
    </div>
    <GitOutputPanel git={git} />
    {picking && <RevisionPicker {...PICKS[picking]} refs={refs} working close={() => setPicking(null)} choose={rev => pick(picking, rev)} />}
    {dialog && <WorkbenchDialog action={dialog} close={() => setDialog(null)} />}
  </div>
}

function SectionTab({ selected, select, children }: { selected: boolean; select: () => void; children: ReactNode }) {
  return <button role="tab" aria-selected={selected} onClick={select}
    className={cn("rounded-sm px-2 py-1 pointer-coarse:min-h-11", selected ? "bg-accent font-medium" : "text-muted-foreground hover:bg-accent")}>{children}</button>
}

/** The button that picks one side, naming it as the tab has it and the commit it reached. */
function SidePicker({ role, side, resolved, open }: { role: Role; side: CompareSide; resolved: ResolvedSide | null | undefined; open: () => void }) {
  const name = sideName(side)
  return <Button variant="outline" size="xs" className="max-w-64 min-w-0 rounded-sm pointer-coarse:min-h-11" aria-label={`${role === "base" ? "Base" : "Head"}: ${name}`} onClick={open}>
    <span className="text-muted-foreground">{role}</span>
    <span className="truncate">{name}</span>
    {side.path !== undefined && <span className="truncate font-mono text-muted-foreground">{side.path}</span>}
    {resolved && <code className="font-mono text-muted-foreground">{resolved.id.slice(0, SHORT_HASH)}</code>}
  </Button>
}

function CommitList({ comparison, open }: { comparison: Comparison; open: (id: string) => void }) {
  const color = paint("current")
  return <>
    <ol aria-label="Commits">
      {comparison.commits.map(commit => <li key={commit.id} className="border-b px-3 py-2">
        <CommitSummary commit={{ ...commit, refs: [], boundary: false }} color={color}
          actions={<Action label={OPEN_COMMIT} onClick={() => open(commit.id)}><GitCommitHorizontalIcon /></Action>} />
      </li>)}
    </ol>
    {comparison.commits.length === 0 && <p className="wb-empty">{NO_COMMITS}</p>}
    {comparison.commits_truncated && <p role="note" className="px-3 py-2 text-xs text-muted-foreground">Showing the first {comparison.commits.length.toLocaleString()} commits</p>}
  </>
}
