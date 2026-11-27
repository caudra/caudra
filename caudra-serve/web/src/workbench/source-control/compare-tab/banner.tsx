import type { ReactNode } from "react"
import { cn } from "cn"
import { CircleAlertIcon, CircleCheckIcon, CircleDotIcon, LoaderCircleIcon } from "lucide-react"

import { FileTypeIcon } from "#web/components/file-icon"
import { Button } from "#web/components/ui/button"
import type { Mergeability, ResolvedSide } from "@/workbench/schema"
import type { Client } from "../commit-detail"
import { changeTitle } from "../model"
import { useMergeability, type MergeCheck } from "./use-compare"

export const CHECKING = "Checking mergeability…"
export const STILL_CHECKING = "Still checking mergeability. Refresh to check again."
export const COMMIT_TO_CHECK = "Commit your changes to check mergeability."
export const PREVIEW_CONFLICT = "Preview Conflict"
const MORE_CONFLICTS = "More files conflict than are listed."

type Conflicts = Extract<Mergeability, { state: "conflicts" }>
type ConflictFile = Conflicts["files"][number]

export function conflictCount(count: number): string {
  return count === 1 ? "1 conflicting file" : `${count} conflicting files`
}

/** What a mergeability says, in the names `base` and `head` go by. */
export function mergeText(check: MergeCheck, base: string, head: string): string {
  if (check.kind === "loading") return CHECKING
  if (check.kind === "error") return check.error
  const answer = check.value
  switch (answer.state) {
    case "checking": return CHECKING
    case "still_checking": return STILL_CHECKING
    case "up_to_date": return `Already up to date. ${base} has every commit of ${head}.`
    case "fast_forward": return `Fast-forward. ${base} can move up to ${head}.`
    case "clean": return `Able to merge. ${head} merges into ${base} without conflicts.`
    case "unrelated": return `No common history. ${base} and ${head} share no commits.`
    case "conflicts": return `${conflictCount(answer.files.length)}. Merging ${head} into ${base} stops for you to resolve them.`
  }
}

function conflictKind({ kind }: ConflictFile, base: string, head: string): string {
  switch (kind) {
    case "content": return "Changed on both sides"
    case "add_add": return "Added on both sides"
    case "modify_delete": return `Changed in ${base}, deleted in ${head}`
    case "delete_modify": return `Deleted in ${base}, changed in ${head}`
    case "rename": return "Moved apart"
    case "binary": return "Binary, changed on both sides"
    case "type": return "Changed type"
  }
}

type MergeBannerProps = {
  client: Client
  base: ResolvedSide
  head: ResolvedSide
  /** Asks the server again when it changes. */
  reread: number
  preview: (file: ConflictFile) => void
  /** What the banner offers beside how the merge goes, such as merging. */
  actions?: (mergeability: Mergeability) => ReactNode
}

/** How merging `head` into `base` goes, and each file that would conflict. */
export function MergeBanner({ client, base, head, reread, preview, actions }: MergeBannerProps) {
  const check = useMergeability(client, base.id, head.id, reread)
  const answer = check.kind === "ready" ? check.value : null
  const settled = answer !== null && answer.state !== "checking" && answer.state !== "still_checking" ? answer : null
  const tone = check.kind === "error" || settled?.state === "conflicts" || settled?.state === "unrelated" ? "warning" : settled ? "good" : "busy"
  return <section aria-label="Mergeability" className="shrink-0 border-b px-3 py-2 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      {tone === "busy" ? <LoaderCircleIcon aria-hidden className="size-4 shrink-0 animate-spin text-muted-foreground motion-reduce:animate-none" />
        : tone === "good" ? <CircleCheckIcon aria-hidden className="size-4 shrink-0 text-(--git-added)" />
        : <CircleAlertIcon aria-hidden className="size-4 shrink-0 text-destructive" />}
      <p role="status" className={cn("min-w-0 flex-1", check.kind === "error" && "text-destructive")}>{mergeText(check, base.name, head.name)}</p>
      {settled && actions?.(settled)}
    </div>
    {settled?.state === "conflicts" && <ul aria-label="Conflicting files" className="mt-2 space-y-0.5">
      {settled.files.map(file => <li key={file.path} className="flex min-h-8 items-center gap-2">
        <FileTypeIcon path={file.path} />
        <span className="min-w-0 truncate font-mono" title={changeTitle(file)}>{changeTitle(file)}</span>
        <span className="shrink-0 text-muted-foreground">{conflictKind(file, base.name, head.name)}</span>
        <span className="flex-1" />
        <Button variant="outline" size="xs" className="pointer-coarse:min-h-11" aria-label={`${PREVIEW_CONFLICT} in ${changeTitle(file)}`} onClick={() => preview(file)}>{PREVIEW_CONFLICT}</Button>
      </li>)}
      {settled.truncated && <li role="note" className="text-muted-foreground">{MORE_CONFLICTS}</li>}
    </ul>}
  </section>
}

/** Says a working tree head has no mergeability until it is committed. */
export function CommitToCheck() {
  return <section aria-label="Mergeability" className="flex shrink-0 items-center gap-2 border-b px-3 py-2 text-xs">
    <CircleDotIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
    <p role="status">{COMMIT_TO_CHECK}</p>
  </section>
}
