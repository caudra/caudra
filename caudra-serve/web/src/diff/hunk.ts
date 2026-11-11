import type { HunkAction, HunkRequest } from "@/workbench/schema"
import type { DiffStructure, HunkRef, Side } from "./model"

/** VS Code's chords for staging and reverting the selected ranges. Unstage takes Mod-Alt-U
 * as its second stroke, since browsers keep VS Code's Ctrl+N for a new window. */
export const HUNK_KEYS: Record<HunkAction, string> = {
  stage: "Mod-k Mod-Alt-s",
  unstage: "Mod-k Mod-Alt-u",
  revert: "Mod-k Mod-r",
}

/** A CodeMirror key such as `Mod-k Mod-Alt-s` as the help shows keys: `Mod+K Mod+Alt+S`. */
export function keyText(key: string): string {
  return key.split(" ").map(stroke => stroke.split("-").map(part => part.length === 1 ? part.toUpperCase() : part).join("+")).join(" ")
}

/** The lines `git/hunk` moves for hunk `index` of `structure`: where each side starts, and how
 * many of the hunk's rows hold a line of that side. */
export function hunkLines(structure: DiffStructure, index: number): Pick<HunkRequest, "before" | "after"> {
  const { before_start, after_start, rows } = structure.hunks[index]
  const removed = rows.filter(row => row[0] === "-").length
  const added = rows.filter(row => row[0] === "+").length
  return { before: [before_start, rows.length - added], after: [after_start, rows.length - removed] }
}

/** The hunk that holds `line` of `side`, where an empty range holds the line it sits before. */
export function hunkAt(hunks: readonly HunkRef[], side: Side, line: number): HunkRef | undefined {
  return hunks.find(hunk => line >= hunk[side].start && (line < hunk[side].end || line === hunk[side].start))
}
