import { lazy, Suspense, useMemo, useRef, useState } from "react"
import { ChevronRightIcon } from "lucide-react"
import { cn } from "cn"

import type { AppSource } from "@/apps/api"
import { revisionChanges, type ChangeKind, type FileChange } from "@/apps/source"
import { useAppSource, type SourceView } from "@/headless/use-apps"
import { changedFilesLabel } from "#web/changes/tree"
import { Notice } from "#web/components/surfaces/notice"
import { DiffLayoutToggle } from "#web/diff/layout-toggle"
import { lineStat } from "#web/diff/model"
import { DiffPending } from "#web/diff/pending"
import { useSplitDiffs, useSplitFits } from "#web/diff/split-setting"
import { useSmallScreen } from "#web/hooks/use-mobile"

const DiffView = lazy(() => import("#web/diff/view"))

export const NO_CHANGES = "This revision changed no files."
export const LOADING_CHANGES = "Loading changes…"
export const NO_TEXT_DIFF = "One side of this file is not text or is too large for this page, so it is not compared line by line."
export const CHANGE_KINDS: Record<ChangeKind, string> = { added: "Added", removed: "Removed", changed: "Changed" }
/** Files past this many start folded, so a large change does not open every diff at once. */
const OPEN_FILES = 8

interface Counted extends FileChange {
  /** Lines added and removed, or null when a side has no text. */
  stat: { added: number; removed: number } | null
}

const files = (count: number) => `${count} ${count === 1 ? "file" : "files"}`

/** How many files changed, with the lines added and removed in those compared line by line, and how many were not. */
export function changesSummary(changed: number, added: number, removed: number, uncompared: number): string {
  if (uncompared === 0) return changedFilesLabel(changed, added, removed)
  const left = `${files(uncompared)} not compared`
  return uncompared === changed ? `${files(changed)} changed (${left})` : `${files(changed)} changed (+${added} −${removed}, ${left})`
}

function counted(base: AppSource | null, head: AppSource): Counted[] {
  return revisionChanges(base, head).map((change) => {
    const old = change.old ? change.old.text : ""
    const next = change.next ? change.next.text : ""
    return { ...change, stat: old === null || next === null ? null : lineStat(old, next) }
  })
}

function ChangedFile({ change, split, open: opened }: { change: Counted; split: boolean; open: boolean }) {
  const [open, setOpen] = useState(opened)
  const { stat } = change
  return (
    <li className="overflow-hidden rounded-md border" data-testid="revision-change" data-path={change.path} data-kind={change.kind}>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="flex min-h-9 w-full min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 px-2 py-1.5 text-left text-xs hover:bg-accent pointer-coarse:min-h-11">
        <ChevronRightIcon aria-hidden className={cn("size-4 shrink-0 transition-transform motion-reduce:transition-none", open && "rotate-90")} />
        <span className="min-w-0 font-mono break-all">{change.path}</span>
        <span className="text-muted-foreground">{CHANGE_KINDS[change.kind]}</span>
        {stat && (
          <>
            <span className="text-emerald-700 dark:text-emerald-400">+{stat.added}</span>
            <span className="text-red-700 dark:text-red-400">−{stat.removed}</span>
          </>
        )}
      </button>
      {open &&
        (stat === null ? (
          <p className="border-t p-2 text-xs text-muted-foreground">{NO_TEXT_DIFF}</p>
        ) : (
          <div className="max-h-[32rem] overflow-auto border-t">
            <Suspense fallback={<DiffPending compact />}>
              <DiffView path={change.path} old={change.old?.text ?? ""} next={change.next?.text ?? ""} split={split} fit compact />
            </Suspense>
          </div>
        ))}
    </li>
  )
}

function failure(...views: SourceView[]): string | null {
  for (const view of views) if (view.state === "failed") return view.message
  return null
}

/** What revision `head` of app `app` changed against revision `base`, or against no files when `base` is null: each
 * file with how it changed and its diff, split where the pane is wide enough and split is chosen. The counts come from
 * a diff of whole lines, and only an open file builds its full diff. */
export default function RevisionDiff({ app, head, base }: { app: string; head: string; base: string | null }) {
  const headView = useAppSource(app, head)
  const baseView = useAppSource(app, base)
  const box = useRef<HTMLDivElement>(null)
  const smallScreen = useSmallScreen()
  const [split, setSplit] = useSplitDiffs()
  const fits = useSplitFits(box) && !smallScreen
  const changes = useMemo(
    () => (headView.state === "ready" && baseView.state === "ready" ? counted(base === null ? null : baseView.source, headView.source) : null),
    [headView, baseView, base]
  )
  const failed = failure(headView, baseView)
  const compared = changes?.flatMap((change) => (change.stat ? [change.stat] : [])) ?? []
  const added = compared.reduce((sum, stat) => sum + stat.added, 0)
  const removed = compared.reduce((sum, stat) => sum + stat.removed, 0)
  return (
    <div ref={box} className="flex min-w-0 flex-col gap-2" data-testid="revision-diff">
      {failed !== null && <Notice tone="danger" role="alert">{failed}</Notice>}
      {failed === null && changes === null && <p role="status" className="text-sm text-muted-foreground">{LOADING_CHANGES}</p>}
      {changes && (
        <>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-xs text-muted-foreground" data-testid="revision-diff-summary">
              {changes.length === 0 ? NO_CHANGES : changesSummary(changes.length, added, removed, changes.length - compared.length)}
            </p>
            {changes.length > 0 && <DiffLayoutToggle split={split} fits={fits} onSplit={setSplit} />}
          </div>
          <ul className="flex flex-col gap-2">
            {changes.map((change, index) => <ChangedFile key={change.path} change={change} split={split && fits} open={index < OPEN_FILES} />)}
          </ul>
        </>
      )}
    </div>
  )
}
