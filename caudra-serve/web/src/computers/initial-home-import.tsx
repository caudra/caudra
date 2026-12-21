import { lazy, Suspense, useEffect, useId, useState } from "react"
import { ArrowLeftIcon, FolderIcon, LoaderCircleIcon, SearchIcon } from "lucide-react"
import { toast } from "sonner"

import type { ComputerRefusal } from "@/computers/api"
import {
  ACKNOWLEDGE,
  CHOOSE_MORE,
  chosenText,
  childrenOf,
  COMPARE,
  CONFLICT_DETAIL,
  defaultPicks,
  FILES,
  FOLDER_MERGED,
  FOLDER_NEW,
  HIDE,
  IMPORT_DETAIL,
  IMPORT_TITLE,
  importedChanges,
  importedText,
  importLabel,
  IMPORTING,
  isConflict,
  isWithin,
  MAX_CHANGES,
  NEW,
  NO_DIFF,
  NOTHING_CHOSEN,
  NOTHING_TO_IMPORT,
  READING_FILES,
  REPLACE,
  REVIEW,
  reviewSummary,
  REVIEWING,
  SKIP,
  textOf,
  TOO_MANY,
  EMPTY_FOLDER,
  EXCLUDED_IMPORT,
  type HomeChange,
  type HomeEntry,
  type HomeReview,
  type InitialHome,
} from "@/computers/initial-home"
import { isComputerRefusal } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { DiffPending } from "#web/diff/pending"
import { formatBytes } from "#web/lib/bytes"
import { Breadcrumbs, EntryIcon, EntryText, Warning } from "./initial-home-parts"
import { FailedRead } from "./parts"
import { refusalText } from "./template-dialogs"

const DiffView = lazy(() => import("#web/diff/view"))

type Sides = { old: string | null; next: string | null }

function ChangeDiff({ home, change }: { home: InitialHome; change: HomeChange }) {
  const [sides, setSides] = useState<Sides | ComputerRefusal | null>(null)
  useEffect(() => {
    let live = true
    void (async () => {
      const [next, old] = await Promise.all([
        home.read("draft", { path: change.path, token: change.source }),
        change.destination === null ? new Uint8Array() : home.read("initial", { path: change.path, token: change.destination }),
      ])
      if (!live) return
      if (isComputerRefusal(next)) setSides(next)
      else if (isComputerRefusal(old)) setSides(old)
      else setSides({ old: textOf(old), next: textOf(next) })
    })()
    return () => {
      live = false
    }
  }, [home, change])
  if (sides === null) return <DiffPending compact />
  if (isComputerRefusal(sides)) return <Notice tone="danger" role="alert"><ServerText message={refusalText(sides)} /></Notice>
  if (sides.old === null || sides.next === null) return <p className="text-xs text-muted-foreground">{NO_DIFF}</p>
  return (
    <div className="max-h-96 overflow-auto rounded-md border" data-testid="initial-home-diff">
      <Suspense fallback={<DiffPending compact />}>
        <DiffView path={change.path} old={sides.old} next={sides.next} fit compact />
      </Suspense>
    </div>
  )
}

function ChangeRow({ home, change, picked, pick }: { home: InitialHome; change: HomeChange; picked: boolean; pick: (picked: boolean) => void }) {
  const id = useId()
  const [comparing, setComparing] = useState(false)
  const conflict = isConflict(change)
  return (
    <li className="flex flex-col gap-1.5 rounded-md border p-2" data-testid="initial-home-change" data-path={change.path} data-conflict={conflict} data-picked={picked}>
      <div className="flex flex-wrap items-start gap-2">
        {change.kind === "directory" ? (
          <FolderIcon aria-hidden className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
        ) : conflict ? null : (
          <Checkbox id={`${id}-pick`} checked={picked} onCheckedChange={(checked) => pick(checked === true)} className="mt-0.5" data-testid="initial-home-change-pick" />
        )}
        <label htmlFor={change.kind === "file" && !conflict ? `${id}-pick` : undefined} className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="font-mono text-sm break-all">{change.path}</span>
          <span className="text-xs text-muted-foreground">
            {change.kind === "directory" ? (change.destination === null ? FOLDER_NEW : FOLDER_MERGED) : `${conflict ? CONFLICT_DETAIL : NEW} · ${formatBytes(change.size)}`}
          </span>
        </label>
        {change.kind === "file" && (
          <Button type="button" variant="ghost" size="sm" aria-expanded={comparing} className="pointer-coarse:min-h-11" onClick={() => setComparing(!comparing)} data-testid="initial-home-compare">
            <SearchIcon aria-hidden />
            {comparing ? HIDE : COMPARE}
          </Button>
        )}
      </div>
      {conflict && (
        <div role="radiogroup" aria-label={change.path} className="flex flex-wrap gap-1.5">
          {[{ value: false, label: SKIP }, { value: true, label: REPLACE }].map((choice) => (
            <label key={choice.label} className="flex min-h-9 cursor-pointer items-center gap-2 rounded-md border px-2.5 text-sm has-checked:border-primary has-checked:bg-primary/5 has-focus-visible:ring-2 has-focus-visible:ring-ring pointer-coarse:min-h-11">
              <input type="radio" name={`${id}-choice`} checked={picked === choice.value} onChange={() => pick(choice.value)} className="size-4 accent-primary" data-testid={`initial-home-${choice.value ? "replace" : "skip"}`} />
              {choice.label}
            </label>
          ))}
        </div>
      )}
      {change.warning && <Warning text={change.warning} />}
      {comparing && <ChangeDiff home={home} change={change} />}
    </li>
  )
}

function Review({ home, review, back, imported }: { home: InitialHome; review: HomeReview; back: () => void; imported: (entries: HomeEntry[]) => void }) {
  const [picks, setPicks] = useState(() => defaultPicks(review.changes))
  const [acknowledged, setAcknowledged] = useState(false)
  const [busy, setBusy] = useState(false)
  const selected = importedChanges(review.changes, picks)
  const warned = selected.some((change) => change.warning !== undefined)
  const tooMany = selected.length > MAX_CHANGES
  const ready = !busy && selected.length > 0 && !tooMany && (!warned || acknowledged)
  const pick = (path: string, picked: boolean) => {
    if (busy) return
    setAcknowledged(false)
    const next = new Set(picks)
    if (picked) next.add(path)
    else next.delete(path)
    setPicks(next)
  }
  const submit = async () => {
    if (!ready) return
    setBusy(true)
    const answer = await home.import(selected)
    setBusy(false)
    if (isComputerRefusal(answer)) {
      toast.error(refusalText(answer))
      return
    }
    toast.success(importedText(selected.length))
    imported(answer)
  }
  return (
    <>
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4" data-testid="initial-home-review">
        <div className="flex flex-wrap items-center gap-2">
          <Button type="button" variant="ghost" size="sm" disabled={busy} className="pointer-coarse:min-h-11" onClick={back} data-testid="initial-home-review-back">
            <ArrowLeftIcon aria-hidden />
            {CHOOSE_MORE}
          </Button>
          <p className="text-sm text-muted-foreground" data-testid="initial-home-review-summary">{reviewSummary(review.changes)}</p>
        </div>
        {review.exclusions.length > 0 && (
          <section aria-label={EXCLUDED_IMPORT} className="flex flex-col gap-1" data-testid="initial-home-exclusions">
            <h3 className="text-sm font-medium">{EXCLUDED_IMPORT}</h3>
            <ul className="flex flex-col gap-1">
              {review.exclusions.map((entry) => (
                <li key={entry.path} className="flex items-start gap-2 rounded-md bg-muted/50 px-2 py-1.5" data-testid="initial-home-exclusion" data-path={entry.path}>
                  <EntryIcon entry={entry} />
                  <span className="flex min-w-0 flex-col gap-0.5">
                    <span className="font-mono text-sm break-all">{entry.path}</span>
                    {entry.warning && <Warning text={entry.warning} />}
                  </span>
                </li>
              ))}
            </ul>
          </section>
        )}
        {review.changes.length === 0 ? (
          <p className="text-sm text-muted-foreground">{NOTHING_TO_IMPORT}</p>
        ) : (
          <ul aria-label={FILES} className="flex flex-col gap-2">
            {review.changes.map((change) => <ChangeRow key={change.path} home={home} change={change} picked={picks.has(change.path)} pick={(picked) => pick(change.path, picked)} />)}
          </ul>
        )}
      </div>
      <div className="flex shrink-0 flex-col gap-2 border-t bg-muted/50 p-4 pb-[max(1rem,env(safe-area-inset-bottom))]">
        {tooMany && <Notice tone="warning" role="alert" data-testid="initial-home-too-many">{TOO_MANY}</Notice>}
        {warned && (
          <label className="flex min-h-9 items-start gap-2 text-sm pointer-coarse:min-h-11">
            <Checkbox checked={acknowledged} onCheckedChange={(checked) => setAcknowledged(checked === true)} className="mt-0.5" data-testid="initial-home-acknowledge" />
            {ACKNOWLEDGE}
          </label>
        )}
        <div className="flex flex-wrap items-center justify-end gap-2">
          {selected.length === 0 && <span className="text-xs text-muted-foreground">{NOTHING_TO_IMPORT}</span>}
          <Button type="button" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" onClick={() => void submit()} data-testid="initial-home-import-submit">
            {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
            {busy ? IMPORTING : importLabel(selected.length)}
          </Button>
        </div>
      </div>
    </>
  )
}

function DraftRow({ entry, checked, inherited, toggle, open }: { entry: HomeEntry; checked: boolean; inherited: boolean; toggle: (picked: boolean) => void; open: () => void }) {
  const id = useId()
  const content = (
    <>
      <EntryIcon entry={entry} />
      <EntryText entry={entry} area="draft" />
    </>
  )
  return (
    <li className="flex items-start gap-2 rounded-md px-2 py-1.5" data-testid="initial-home-draft-entry" data-path={entry.path} data-kind={entry.kind}>
      <Checkbox id={id} checked={checked} disabled={entry.kind === "excluded" || inherited} onCheckedChange={(picked) => toggle(picked === true)} aria-label={entry.path} className="mt-1" data-testid="initial-home-draft-pick" />
      {entry.kind === "directory" ? (
        <button type="button" onClick={open} className="flex min-h-9 min-w-0 flex-1 items-start gap-2 rounded-md text-left hover:bg-accent/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none pointer-coarse:min-h-11">{content}</button>
      ) : (
        <label htmlFor={id} className="flex min-h-9 min-w-0 flex-1 items-start gap-2 pointer-coarse:min-h-11">{content}</label>
      )}
    </li>
  )
}

export function InitialHomeImport({ home, back, imported }: { home: InitialHome; back: () => void; imported: (entries: HomeEntry[]) => void }) {
  const [entries, setEntries] = useState<HomeEntry[] | null>(null)
  const [failure, setFailure] = useState<ComputerRefusal | null>(null)
  const [folder, setFolder] = useState("")
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [review, setReview] = useState<HomeReview | null>(null)
  const [reviewing, setReviewing] = useState(false)
  const load = async () => {
    setFailure(null)
    const answer = await home.list("draft")
    if (isComputerRefusal(answer)) setFailure(answer)
    else setEntries(answer)
  }
  useEffect(() => {
    void load()
  }, [home])
  if (review) return <Review home={home} review={review} back={() => setReview(null)} imported={imported} />
  const listed = entries ? childrenOf(entries, folder) : []
  const implied = (path: string) => [...chosen].some((parent) => parent !== path && isWithin(path, parent))
  const toggle = (path: string, picked: boolean) => {
    const next = new Set([...chosen].filter((other) => !isWithin(other, path) || other === path))
    if (picked) next.add(path)
    else next.delete(path)
    setChosen(next)
  }
  const submit = async () => {
    if (chosen.size === 0 || reviewing) return
    setReviewing(true)
    const answer = await home.review([...chosen])
    setReviewing(false)
    if (isComputerRefusal(answer)) toast.error(refusalText(answer))
    else setReview(answer)
  }
  return (
    <>
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4" data-testid="initial-home-pick">
        <div className="flex flex-wrap items-center gap-2">
          <Button type="button" variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={back} data-testid="initial-home-pick-back">
            <ArrowLeftIcon aria-hidden />
            {FILES}
          </Button>
          <h3 className="text-sm font-medium">{IMPORT_TITLE}</h3>
        </div>
        <p className="text-sm text-muted-foreground">{IMPORT_DETAIL}</p>
        <Breadcrumbs folder={folder} go={setFolder} />
        {failure && <FailedRead refusal={failure} retry={() => void load()} />}
        {!entries && !failure && <p role="status" className="text-sm text-muted-foreground">{READING_FILES}</p>}
        {entries && listed.length === 0 && <p className="text-sm text-muted-foreground">{EMPTY_FOLDER}</p>}
        {listed.length > 0 && (
          <ul aria-label={FILES} className="flex flex-col gap-0.5">
            {listed.map((entry) => {
              const inherited = implied(entry.path)
              return <DraftRow key={entry.path} entry={entry} checked={inherited || chosen.has(entry.path)} inherited={inherited} toggle={(picked) => toggle(entry.path, picked)} open={() => setFolder(entry.path)} />
            })}
          </ul>
        )}
      </div>
      <div className="flex shrink-0 flex-wrap items-center justify-end gap-2 border-t bg-muted/50 p-4 pb-[max(1rem,env(safe-area-inset-bottom))]">
        <span className="text-xs text-muted-foreground" data-testid="initial-home-chosen">{chosen.size === 0 ? NOTHING_CHOSEN : chosenText(chosen.size)}</span>
        <Button type="button" disabled={chosen.size === 0 || reviewing} aria-busy={reviewing} className="pointer-coarse:min-h-11" onClick={() => void submit()} data-testid="initial-home-review-submit">
          {reviewing && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {reviewing ? REVIEWING : REVIEW}
        </Button>
      </div>
    </>
  )
}
