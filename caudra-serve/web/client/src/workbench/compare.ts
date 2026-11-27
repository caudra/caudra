import { worktreeKey, worktreeRef, type CenterTab, type CompareSide, type WorktreeRef } from "@/center/model"
import { SHORT_HASH } from "./model"
import type { GitRefs } from "./schema"

export const WORKING_TREE = "Working tree"
export const HEAD = "HEAD"
export const NOTHING_SELECTED = "Nothing is selected to compare with."
export const OTHER_WORKTREE = "The selection is in another worktree."
export const SELECT_A_FILE = "Select a file to compare with a file."
export const SELECT_A_FOLDER = "Select a folder to compare with a folder."
export const SAME_ITEM = "This is the selected item."
const ROOT = "/"
/** Where each kind of ref lives under `refs/`. */
const REF_PREFIXES = { branch: "refs/heads/", remote: "refs/remotes/", tag: "refs/tags/" } as const

type CompareTab = Extract<CenterTab, { kind: "compare" }>

/** A file or folder, `path` empty for the whole worktree, at revision `rev`,
 * else in the working tree. A file's `rev` is a commit id, as a file diff
 * reads only those; a folder's may be any revision spec. `revLabel` names
 * `rev` where the spec itself reads poorly, as a full commit id does. */
export interface CompareItem {
  worktree: WorktreeRef
  rev?: string
  revLabel?: string
  path: string
  kind: "file" | "folder"
}

/** The item Select for Compare picked, named as a compare shows it. */
export type CompareSelection = CompareItem & { label: string }

/** `a.ts (v1.2)`, or for the whole worktree the revision alone. */
export function compareItemLabel({ path, rev, revLabel }: CompareItem): string {
  const at = revLabel ?? sideName({ rev })
  return path === "" ? at : `${path.slice(path.lastIndexOf("/") + 1)} (${at})`
}

/** Why `target` cannot be compared with `selected`, or null when it can. */
export function compareRefusal(selected: CompareSelection | null, target: CompareItem): string | null {
  if (selected === null) return NOTHING_SELECTED
  if (worktreeKey(selected.worktree) !== worktreeKey(target.worktree)) return OTHER_WORKTREE
  if (selected.kind !== target.kind) return target.kind === "file" ? SELECT_A_FILE : SELECT_A_FOLDER
  return selected.path === target.path && selected.rev === target.rev ? SAME_ITEM : null
}

/** The side of a compare tab `item` stands for. */
export function compareSide({ rev, path }: CompareItem): CompareSide {
  return { ...rev === undefined ? {} : { rev }, ...path === "" ? {} : { path } }
}

/** The full name of the branch, remote branch or tag `name`, which no other ref can shadow. */
export function qualifiedRef(kind: keyof typeof REF_PREFIXES, name: string): string {
  return `${REF_PREFIXES[kind]}${name}`
}

/** `rev` without the `refs/heads/`, `refs/remotes/` or `refs/tags/` a full ref name starts with. */
export function shortRef(rev: string): string {
  const prefix = Object.values(REF_PREFIXES).find(prefix => rev.startsWith(prefix) && rev.length > prefix.length)
  return prefix ? rev.slice(prefix.length) : rev
}

export function sideName({ rev }: CompareSide): string {
  return rev === undefined ? WORKING_TREE : shortRef(rev)
}

/** Whether `side` is a whole revision, whose history a compare can walk. */
export function isRootRevision(side: CompareSide): boolean {
  return side.rev !== undefined && side.path === undefined
}

/** Whether both sides are whole revisions, which compare by their commits and merge. */
export function comparesHistory({ base, head }: Pick<CompareTab, "base" | "head">): boolean {
  return isRootRevision(base) && isRootRevision(head)
}

/** Whether the head can read from where it met the base or directly against
 * it: a whole revision as the base, and a whole revision or the whole working tree as the head. */
export function choosesDirect({ base, head }: Pick<CompareTab, "base" | "head">): boolean {
  return isRootRevision(base) && head.path === undefined
}

/** `main...feature` from where the two met, `main..feature` directly, or each folder at its side. */
export function compareTitle(tab: Pick<CompareTab, "base" | "head" | "direct">): string {
  const { base, head } = tab
  if (base.path === undefined && head.path === undefined) return `${sideName(base)}${tab.direct && choosesDirect(tab) ? ".." : "..."}${sideName(head)}`
  return `${base.path ?? ROOT} (${sideName(base)}) ↔ ${head.path ?? ROOT} (${sideName(head)})`
}

export function mergePreviewNote(head: string, base: string): string {
  return `Preview of merging ${head} into ${base}. Nothing is written.`
}

/** Compare Branches' sides: the checked-out branch, else `HEAD`, against its
 * upstream, else the default branch, else another branch, for the tab's pickers to change. */
export function branchComparison({ current, upstream, branch_states, branches }: Pick<GitRefs, "current" | "upstream" | "branch_states" | "branches">): Pick<CompareTab, "base" | "head"> {
  const head = current ?? HEAD
  const base = [upstream?.name, branch_states.default?.name, ...branches.map(branch => branch.name)].find(name => name !== undefined && name !== head) ?? head
  return { base: { rev: base }, head: { rev: head } }
}

/** The file a tab shows, as Select for Compare takes it: at the commit a diff's new side reads, else in the working tree. */
export function tabCompareItem(tab: Extract<CenterTab, { kind: "file" | "diff" | "merge" }>): CompareItem {
  const rev = tab.kind === "diff" && tab.target !== "working" && tab.target !== "staged" ? tab.revision : undefined
  return { worktree: worktreeRef(tab), path: tab.path, kind: "file", ...rev === undefined ? {} : { rev, revLabel: rev.slice(0, SHORT_HASH) } }
}

/** What a diff opened from the compare says it shows. */
export function compareLabel(tab: Pick<CompareTab, "base" | "head" | "direct">): string {
  return comparesHistory(tab) ? `Changes ${compareTitle(tab)}` : `${sideName(tab.head)} vs ${sideName(tab.base)}`
}
