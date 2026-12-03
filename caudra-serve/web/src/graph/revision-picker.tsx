import type { Revisions } from "@/graph/schema"
import { REVISION, WORKING_TREE } from "./graph-words"

const SHORT_HASH = 7
const SUMMARY_CHARS = 48
const MILLISECONDS = 1000

/** A commit that wrote the file, as a menu names it: its short hash, date and summary. */
export function revisionName({ commit }: Revisions["revisions"][number]): string {
  const date = new Date(commit.committed * MILLISECONDS).toISOString().slice(0, 10)
  const summary = commit.summary.length > SUMMARY_CHARS ? `${commit.summary.slice(0, SUMMARY_CHARS)}…` : commit.summary
  return `${commit.id.slice(0, SHORT_HASH)} · ${date} · ${summary}`
}

/** The version of the file the tab reads: the working tree's, or a commit's. */
export function RevisionPicker({ revisions, revision, pick }: { revisions: Revisions; revision: string | undefined; pick: (revision: string | undefined) => void }) {
  return <label className="flex min-w-0 items-center gap-1 text-xs">
    <span className="sr-only">{REVISION}</span>
    <select aria-label={REVISION} className="h-8 max-w-56 min-w-0 rounded-md border bg-background px-2 text-xs pointer-coarse:h-11" value={revision ?? ""} onChange={event => pick(event.target.value || undefined)}>
      <option value="">{WORKING_TREE}</option>
      {revision !== undefined && !revisions.revisions.some(entry => entry.commit.id === revision) && <option value={revision}>{revision.slice(0, SHORT_HASH)}</option>}
      {revisions.revisions.map(entry => <option key={entry.commit.id} value={entry.commit.id}>{revisionName(entry)}</option>)}
    </select>
  </label>
}
