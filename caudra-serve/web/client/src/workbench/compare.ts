import { worktreeKey, type CenterTab, type CompareSide, type WorktreeRef } from "@/center/model"

export const WORKING_TREE = "Working tree"
export const NOTHING_SELECTED = "Nothing is selected to compare with."
export const OTHER_WORKTREE = "The selection is in another worktree."
export const SELECT_A_FILE = "Select a file to compare with a file."
export const SELECT_A_FOLDER = "Select a folder to compare with a folder."
export const SAME_ITEM = "This is the selected item."
const ROOT = "/"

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
  const at = revLabel ?? rev ?? WORKING_TREE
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

export function sideName({ rev }: CompareSide): string {
  return rev ?? WORKING_TREE
}

/** Whether `side` is a whole revision, whose history a compare can walk. */
export function isRootRevision(side: CompareSide): boolean {
  return side.rev !== undefined && side.path === undefined
}

/** Whether both sides are whole revisions, which compare by their commits and merge. */
export function comparesHistory({ base, head }: Pick<CompareTab, "base" | "head">): boolean {
  return isRootRevision(base) && isRootRevision(head)
}

/** `main...feature` from where the two met, `main..feature` directly, or each folder at its side. */
export function compareTitle(tab: Pick<CompareTab, "base" | "head" | "direct">): string {
  const { base, head } = tab
  if (base.path === undefined && head.path === undefined) return `${sideName(base)}${tab.direct && comparesHistory(tab) ? ".." : "..."}${sideName(head)}`
  return `${base.path ?? ROOT} (${sideName(base)}) ↔ ${head.path ?? ROOT} (${sideName(head)})`
}

export function mergePreviewNote(head: string, base: string): string {
  return `Preview of merging ${head} into ${base}. Nothing is written.`
}

/** What a diff opened from the compare says it shows. */
export function compareLabel(tab: Pick<CompareTab, "base" | "head" | "direct">): string {
  return comparesHistory(tab) ? `Changes ${compareTitle(tab)}` : `${sideName(tab.head)} vs ${sideName(tab.base)}`
}
