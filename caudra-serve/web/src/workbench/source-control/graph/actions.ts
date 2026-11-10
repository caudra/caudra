import { toast } from "sonner"

import type { WorktreeRef } from "@/center/model"
import { copyText } from "@/lib/clipboard"
import type { workbenchClient } from "../../client"
import type { ActionDialog } from "../../dialogs"
import { SHORT_HASH } from "../../model"
import type { useOpenInTab } from "../../open"
import type { RangeFiles } from "../../schema"
import type { GitRunner } from "../use-git"
import type { GraphCommit, GraphItem, GraphState } from "./use-graph"

export type CommitActions = {
  copyId: () => void
  copyMessage: () => void
  checkout: () => void
  branch: () => void
  tag: () => void
  cherryPick: () => void
  /** Opens the graph tab at the commit, from where the graph tab is not. */
  showInGraph?: () => void
}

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

export function changesetFiles(client: ReturnType<typeof workbenchClient>, { revision, base }: Changeset): Promise<RangeFiles> {
  return base ? client.range(base, revision) : client.commitDetail(revision)
}

/** What a changeset's file offers: its change there, the file as it is now
 * when `present` there, or the file as `revision` left it. */
export type FileCommands = {
  revision: string
  openChanges: (file: { path: string; from?: string }, pin: boolean) => void
  openFile: (path: string) => void
  openAt: (path: string) => void
  present: (path: string) => boolean
}

export function fileCommands(openInTab: ReturnType<typeof useOpenInTab>, worktree: WorktreeRef, { revision, base }: Changeset, present: (path: string) => boolean): FileCommands {
  return {
    revision,
    openChanges: ({ path, from }, pin) => openInTab.diff(worktree, path, base ? "range" : "commit", { pin, revision, base, from }),
    openFile: path => openInTab.reveal(worktree, path),
    openAt: path => openInTab.diff(worktree, path, "revision", { pin: true, revision }),
    present,
  }
}

export function copy(text: string, what: string) {
  void copyText(text).then(() => toast(`${what} copied`)).catch(() => toast.error(`Could not copy the ${what.toLowerCase()}`))
}

export function commitMessage(commit: Pick<GraphCommit, "summary" | "body">): string {
  return [commit.summary, commit.body].filter(Boolean).join("\n\n")
}

/** What the commit menu does to `commit`, asking through `confirm` first where it changes the repository. */
export function commitActions(commit: GraphCommit, client: ReturnType<typeof workbenchClient>, git: GitRunner, confirm: (dialog: ActionDialog) => void, showInGraph?: () => void): CommitActions {
  const short = commit.id.slice(0, SHORT_HASH)
  return {
    copyId: () => copy(commit.id, "Commit ID"),
    copyMessage: () => copy(commitMessage(commit), "Message"),
    checkout: () => confirm({
      title: `Check out ${short}?`, description: "HEAD moves to this commit, detached from any branch. Commits made there belong to no branch until you create one.", action: "Checkout",
      run: async () => { await git.run(`Checkout ${short}`, () => client.checkoutDetached(commit.id)) },
    }),
    branch: () => confirm({
      title: "Create branch", description: `The new branch starts at ${short} and becomes the checked-out branch.`, action: "Create Branch", initial: "", label: "Branch name",
      run: async name => { await git.run(`Create branch ${name}`, () => client.createBranch(name, commit.id)) },
    }),
    tag: () => confirm({
      title: "Create tag", description: `The tag names ${short}. With a message, it is an annotated tag.`, action: "Create Tag", initial: "", label: "Tag name", note: "Tag message (optional)",
      run: async (name, message) => { await git.run(`Create tag ${name}`, () => client.tag({ name, id: commit.id, ...message.trim() ? { message: message.trim() } : {} })) },
    }),
    cherryPick: () => confirm({
      title: `Cherry-pick ${short}?`, description: `${commit.summary} is applied on top of the checked-out branch as a new commit.`, action: "Cherry Pick",
      run: async () => { await git.run(`Cherry-pick ${short}`, () => client.cherryPick(commit.id)) },
    }),
    ...showInGraph ? { showInGraph } : {},
  }
}
