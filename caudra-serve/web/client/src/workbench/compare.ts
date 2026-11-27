import type { CenterTab, CompareSide } from "@/center/model"

export const WORKING_TREE = "Working tree"
const ROOT = "/"

type CompareTab = Extract<CenterTab, { kind: "compare" }>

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
