import type { CompareSide, WorktreeRef } from "@/center/model"
import { HEAD, type CompareItem } from "@/workbench/compare"
import { copy } from "#web/lib/clipboard"
import { WorkbenchError } from "@/workbench/client"
import type { ActionDialog } from "../../dialogs"
import { SHORT_HASH } from "@/workbench/model"
import type { OpenIntent, useOpenInTab } from "../../open"
import type { RangeFiles } from "@/workbench/schema"
import { commitDetail, type Client } from "../commit-detail"
import type { GitRunner } from "../use-git"
import { commitCount, splitRemoteBranch, type Ref, type RefStates } from "./format"
import type { GraphCommit, GraphItem, GraphState } from "./use-graph"

const CONFLICT = 409

export type CommitActions = {
  /** Reads where the commit's page on the code host is. */
  client: Client
  /** Where Select for Compare finds the commit and its refs. */
  worktree: WorktreeRef
  /** The checked-out branch, which a ref compares with, else null on a detached `HEAD`. */
  current: string | null
  /** Opens the commit in a tab of its own, kept unless the intent says otherwise. */
  view: (intent?: OpenIntent) => void
  copyId: () => void
  copyMessage: () => void
  checkout: () => void
  branch: () => void
  tag: () => void
  cherryPick: () => void
  /** The commit's tags, each of which Copy Tag copies. */
  tags: string[]
  /** What the ref menu does to each ref on the commit. */
  ref: (ref: Ref) => RefActions
  /** Opens the graph tab at the commit, from where the graph tab is not. */
  showInGraph?: () => void
}

/** What the ref menu offers for one ref. Checkout and delete are null where
 * they cannot apply, as on the checked-out branch. A remote branch is
 * deleted on its remote, and fetches from it. */
export type RefActions = {
  copyName: () => void
  checkout: (() => void) | null
  branchFrom: () => void
  remove: (() => void) | null
  /** The remote a remote branch fetches from, and the fetch. */
  fetch?: { remote: string; run: () => void }
}

/** What the ref menu reads of the repository: its remotes, and how each branch stands. */
export type RefContext = { remotes: readonly string[]; states: RefStates }

const commits = (count: number) => `${commitCount(count)} ${count === 1 ? "commit" : "commits"}`

/** What an expanded graph row lists: one commit's files, or, with a `base`,
 * every file that changed from `base` to `revision`. `key` names it. */
export type Changeset = { key: string; revision: string; base?: string }

/** A commit's changeset, or for the incoming and outgoing rows the range
 * from where the branch and its upstream met to the upstream's tip or to
 * `HEAD`. Null when there is no such range to list. */
export function changesetOf({ commit, row }: GraphItem, { head, upstream }: Pick<GraphState, "head" | "upstream">): Changeset | null {
  if (commit) return { key: commit.id, revision: commit.id }
  const base = upstream?.merge_base
  const revision = row.kind === "incoming" ? upstream?.tip : row.kind === "outgoing" ? head : null
  return base && revision ? { key: `${base}..${revision}`, revision, base } : null
}

/** The incoming or outgoing changes as a compare tab shows them: what
 * `upstream` has that the checked-out branch lacks, or the reverse. Null for
 * a commit, or with no upstream. */
export function rangeComparison({ commit, row }: GraphItem, upstream: string | undefined, current: string | null): { base: CompareSide; head: CompareSide } | null {
  if (commit || upstream === undefined || (row.kind !== "incoming" && row.kind !== "outgoing")) return null
  const branch = { rev: current ?? HEAD }
  return row.kind === "incoming" ? { base: branch, head: { rev: upstream } } : { base: { rev: upstream }, head: branch }
}

export function changesetFiles(client: Client, { revision, base }: Changeset): Promise<RangeFiles> {
  return base ? client.range(base, revision) : commitDetail(client, revision)
}

/** What a changeset's file offers: its change there, the file as it is now
 * when `present` there, or the file as `revision` left it. */
export type FileCommands = {
  revision: string
  openChanges: (file: { path: string; from?: string }, intent: OpenIntent) => void
  openFile: (path: string, intent?: OpenIntent) => void
  openAt: (path: string) => void
  present: (path: string) => boolean
  /** The file as Select for Compare takes it, at `revision`. */
  compareAt: (path: string) => CompareItem
}

export function fileCommands(openInTab: ReturnType<typeof useOpenInTab>, worktree: WorktreeRef, { revision, base }: Changeset, present: (path: string) => boolean): FileCommands {
  return {
    revision,
    openChanges: ({ path, from }, intent) => openInTab.diff(worktree, path, base ? "range" : "commit", { ...intent, revision, base, from }),
    openFile: (path, intent) => openInTab.reveal(worktree, path, intent),
    openAt: path => openInTab.diff(worktree, path, "revision", { keep: true, revision }),
    present,
    compareAt: path => ({ worktree, rev: revision, revLabel: revision.slice(0, SHORT_HASH), path, kind: "file" }),
  }
}

/** The whole worktree at `rev` as Select for Compare takes it. */
export function rootAt(worktree: WorktreeRef, rev: string, revLabel = rev): CompareItem {
  return { worktree, rev, revLabel, path: "", kind: "folder" }
}

export function commitMessage(commit: Pick<GraphCommit, "summary" | "body">): string {
  return [commit.summary, commit.body].filter(Boolean).join("\n\n")
}

/** What the commit menu does to `commit`, asking through `confirm` first where it changes the repository. */
export function commitActions(commit: GraphCommit, client: Client, git: GitRunner, confirm: (dialog: ActionDialog) => void, open: Pick<CommitActions, "worktree" | "view" | "showInGraph">, context: RefContext): CommitActions {
  const short = commit.id.slice(0, SHORT_HASH)
  const checkout = () => confirm({
    title: `Check out ${short}?`, description: "HEAD moves to this commit, detached from any branch. Commits made there belong to no branch until you create one.", action: "Checkout",
    run: async () => { await git.run(`Checkout ${short}`, () => client.checkoutDetached(commit.id)) },
  })
  const branchFrom = (from: string, label = from) => confirm({
    title: "Create branch", description: `The new branch starts at ${label} and becomes the checked-out branch.`, action: "Create Branch", initial: "", label: "Branch name",
    run: async name => { await git.run(`Create branch ${name}`, () => client.createBranch(name, from)) },
  })
  return {
    ...open,
    client,
    current: context.states.current,
    copyId: () => copy(commit.id, "Commit ID"),
    copyMessage: () => copy(commitMessage(commit), "Message", true),
    checkout,
    branch: () => branchFrom(commit.id, short),
    tags: commit.refs.filter(ref => ref.kind === "tag").map(ref => ref.name),
    ref: ref => {
      const common = { copyName: () => copy(ref.name, "Name"), branchFrom: () => branchFrom(ref.name) }
      switch (ref.kind) {
        case "head": return { ...common, checkout: null, remove: null }
        case "tag": return { ...common, checkout, remove: () => deleteTag(ref.name, client, git, confirm) }
        case "branch": return { ...common, checkout: () => switchTo(ref.name, client, git), remove: () => deleteBranch(ref.name, false, client, git, confirm) }
        case "remote": {
          const split = splitRemoteBranch(ref.name, context.remotes)
          return {
            ...common,
            checkout: () => checkoutRemote(ref.name, split?.[1] ?? null, context.states, client, git, confirm),
            remove: split && (() => deleteRemoteBranch(ref.name, split, client, git, confirm)),
            ...split && { fetch: { remote: split[0], run: () => { void git.run(`Fetch ${split[0]}`, () => client.fetchRemote({ remote: split[0] })) } } },
          }
        }
      }
    },
    tag: () => confirm({
      title: "Create tag", description: `The tag names ${short}. With a message, it is an annotated tag.`, action: "Create Tag", initial: "", label: "Tag name", note: "Tag message (optional)",
      run: async (name, message) => { await git.run(`Create tag ${name}`, () => client.tag({ name, id: commit.id, ...message.trim() ? { message: message.trim() } : {} })) },
    }),
    cherryPick: () => confirm({
      title: `Cherry-pick ${short}?`, description: `${commit.summary} is applied on top of the checked-out branch as a new commit.`, action: "Cherry Pick",
      run: async () => { await git.run(`Cherry-pick ${short}`, () => client.cherryPick(commit.id)) },
    }),
  }
}

/** Deletes a branch once confirmed. One whose commits nothing else has asks
 * again before it is forced. */
function deleteBranch(name: string, force: boolean, client: Client, git: GitRunner, confirm: (dialog: ActionDialog) => void) {
  confirm({
    title: force ? `Force delete branch ${name}?` : `Delete branch ${name}?`,
    description: force ? `${name} has commits that no upstream or HEAD has. Deleting it anyway loses them unless another ref reaches them.` : `${name} is deleted. Its commits stay where other branches and tags reach them.`,
    action: force ? "Force Delete" : "Delete Branch", destructive: true,
    run: async () => {
      let unmerged = false
      await git.run(`Delete branch ${name}`, () => client.deleteBranch(name, force).catch(error => {
        if (force || !(error instanceof WorkbenchError) || error.status !== CONFLICT) throw error
        unmerged = true
      }))
      if (unmerged) deleteBranch(name, true, client, git, confirm)
    },
  })
}

function switchTo(name: string, client: Client, git: GitRunner) {
  void git.run(`Switch to ${name}`, () => client.switchBranch(name))
}

/** Switches to the remote branch `name`. When its local branch `local`
 * tracks it and is behind, asks first whether to fast-forward that branch,
 * which a branch with commits of its own cannot. */
function checkoutRemote(name: string, local: string | null, states: RefStates, client: Client, git: GitRunner, confirm: (dialog: ActionDialog) => void) {
  const upstream = local === null ? undefined : states.branches.get(local)?.upstream
  if (!upstream || upstream.name !== name || upstream.behind === 0) { switchTo(name, client, git); return }
  const switchOnly = { action: "Switch Only", run: async () => { await git.run(`Switch to ${local}`, () => client.switchBranch(name)) } }
  if (upstream.ahead > 0) {
    confirm({
      title: `${local} has diverged from ${name}`, ...switchOnly,
      description: `${local} has ${commits(upstream.ahead)} that ${name} lacks and is ${commits(upstream.behind)} behind it, so it cannot fast-forward. Switch Only checks out ${local} as it is.`,
    })
    return
  }
  confirm({
    title: `Fast-forward ${local}?`, action: "Fast-forward and Switch", secondary: switchOnly,
    description: `${local} is ${commits(upstream.behind)} behind ${name}. Fast-forward moves it up to ${name} before switching to it. Switch Only checks out ${local} as it is.`,
    run: async () => { await git.run(`Fast-forward ${local}`, () => client.fastForwardSwitch(name)) },
  })
}

function deleteRemoteBranch(name: string, [remote, branch]: [string, string], client: Client, git: GitRunner, confirm: (dialog: ActionDialog) => void) {
  confirm({
    title: `Delete remote branch ${name}?`, action: "Delete Remote Branch", destructive: true,
    description: `${branch} is deleted on ${remote}, for everyone who fetches from it. Its commits stay where other branches and tags reach them.`,
    run: async () => { await git.run(`Delete remote branch ${name}`, () => client.deleteRemoteBranch(name)) },
  })
}

function deleteTag(name: string, client: Client, git: GitRunner, confirm: (dialog: ActionDialog) => void) {
  confirm({
    title: `Delete tag ${name}?`, description: `${name} is deleted from this repository. A remote that has it keeps it.`, action: "Delete Tag", destructive: true,
    run: async () => { await git.run(`Delete tag ${name}`, () => client.deleteTag(name)) },
  })
}
