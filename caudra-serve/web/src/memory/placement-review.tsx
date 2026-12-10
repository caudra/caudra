import { useEffect, useId, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { memoryRefusal } from "@/headless/use-memory-collections"
import { Refused } from "@/lib/api"
import { UNATTENDED_POLICY, type CollectionPatch, type MemoryCollection, type MemoryOwner, type PlacementStatus } from "@/memory/api"
import { BELONGS, DESCRIPTION, EXCLUDES, PROJECT, SENSITIVE, SHOWN_EVERYWHERE, SHOWN_TARGETS, STALE_COLLECTION } from "@/memory/text"
import { useApp } from "@/store"

export const REVIEW_PLACEMENT = "Review note placement"
const REFRESH_MS = 4000
const FIELDS: Record<string, string> = { description: DESCRIPTION, belongs: BELONGS, excludes: EXCLUDES, sensitive: SENSITIVE, everywhere: SHOWN_EVERYWHERE, targets: SHOWN_TARGETS, members: "Nodes" }
const REASONS = { new: "New collection", edited: "Changes since the last review", manual: "On-demand review", unchanged: "No rule changes" }
const STATES = { queued: "Queued", running: "Review in progress", completed: "Review complete", stale: "Review is stale. Start a new review.", superseded: "Replaced by another review" }

function valueText(value: unknown): string {
  if (value === null || value === "") return "None"
  if (typeof value === "boolean") return value ? "Yes" : "No"
  if (Array.isArray(value)) return value.map(valueText).join(", ") || "None"
  if (typeof value === "object" && value !== null && "project" in value) return [value.project, "subpath" in value && value.subpath].filter(Boolean).join("/")
  return typeof value === "string" ? value : JSON.stringify(value) ?? "None"
}

interface Props {
  owner: MemoryOwner
  collection: MemoryCollection
  draft?: CollectionPatch
  addNodes?: string[]
  removeNodes?: string[]
  onClose: () => void
}

export function PlacementReviewDialog({ owner, collection, draft, addNodes, removeNodes, onClose }: Props) {
  const client = useApp((state) => state.memoryClient)
  const [picked, setPicked] = useState<string | null>(null)
  const [status, setStatus] = useState<PlacementStatus | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [starting, setStarting] = useState(false)
  const [reload, setReload] = useState(0)
  const [submitted, setSubmitted] = useState<number>()
  const [blockingJob, setBlockingJob] = useState<number>()
  const [expired, setExpired] = useState(false)
  const field = useId()
  const preview = draft !== undefined || Boolean(addNodes?.length || removeNodes?.length)
  const project = status?.project ?? null
  const watchingOther = blockingJob !== undefined && status?.review?.id === blockingJob
  const review = watchingOther || (status?.review?.preview === preview && (!preview || status.review.id === submitted)) ? status?.review : null
  const active = review?.status === "running" || review?.status === "queued"
  useEffect(() => {
    const abort = new AbortController()
    setError(null)
    void client.placement(owner, collection.id, picked, abort.signal, blockingJob ?? submitted).then((next) => {
      if (!abort.signal.aborted) setStatus(next)
    }, (failure: unknown) => {
      if (abort.signal.aborted) return
      if ((blockingJob ?? submitted) !== undefined && failure instanceof Refused && failure.status === 404) {
        setSubmitted(undefined)
        setBlockingJob(undefined)
        setStatus(null)
        setExpired(true)
      } else setError(memoryRefusal(failure))
    })
    return () => abort.abort()
  }, [client, owner, collection.id, picked, submitted, blockingJob, reload])
  useEffect(() => {
    if (!active || error) return
    const timer = setTimeout(() => setReload((n) => n + 1), REFRESH_MS)
    return () => clearTimeout(timer)
  }, [status, active, error])
  const start = async () => {
    if (!project || starting || active) return
    setStarting(true)
    setExpired(false)
    setError(null)
    try {
      const result = await client.startPlacement(owner, collection.id, collection.revision, { project, ...(!preview ? { policy: UNATTENDED_POLICY } : {}), ...(draft ? { draft } : {}), ...(addNodes?.length ? { add_nodes: addNodes } : {}), ...(removeNodes?.length ? { remove_nodes: removeNodes } : {}) })
      setPicked(project)
      setSubmitted(result.review?.id)
      setBlockingJob(undefined)
      setStatus(result)
    } catch (failure) {
      const details = failure instanceof Refused ? failure.details as { kind?: string; review?: { id?: number } } | undefined : undefined
      if (details?.kind === "placement_busy" && typeof details.review?.id === "number") {
        setPicked(project)
        setBlockingJob(details.review.id)
        setReload((n) => n + 1)
      } else setError(memoryRefusal(failure, STALE_COLLECTION))
    } finally { setStarting(false) }
  }
  const changes = preview ? [
    ...Object.entries(draft ?? {}).map(([key, after]) => ({ field: key, before: collection[key as keyof CollectionPatch], after })),
    ...(addNodes?.length || removeNodes?.length ? [{ field: "members", before: collection.members.map((node) => node.id), after: [...collection.members.filter((node) => !removeNodes?.includes(node.id)).map((node) => node.id), ...(addNodes ?? [])] }] : []),
  ] : (active && !watchingOther ? status?.changes : status?.current_changes) ?? []
  const reason = active && !watchingOther ? status?.reason : status?.current_reason
  const upToDate = !preview && review?.status !== "stale" && status?.up_to_date
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent data-testid="memory-placement" className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{REVIEW_PLACEMENT}: {collection.kind === "local" ? "local" : collection.id}</DialogTitle>
          <DialogDescription>{preview ? "This preview only proposes moves. It does not save your changes or share any notes." : "The dreamer moves notes automatically between this collection and others visible to the project. Each note goes to the projects and nodes configured for its destination, without per-note approval."}</DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-3">
          {expired && <Notice tone="info">The earlier review is no longer available. Showing the current collection instead.</Notice>}
          {error && <Notice tone="danger" role="alert" action={<Button variant="outline" size="sm" onClick={() => setReload((n) => n + 1)}>Reload</Button>}>{error}</Notice>}
          {!status && !error && <p role="status">Loading review…</p>}
          {status && <>
            <p className="font-medium">{preview ? "Proposed changes" : reason && REASONS[reason]}</p>
            {changes.map(({ field: key, before, after }) => <div key={key} className="text-sm break-words">
              <p>{FIELDS[key] ?? key}</p>
              {(preview || reason !== "new") && <p className="whitespace-pre-wrap text-muted-foreground"><span className="sr-only">Before: </span>− {valueText(before)}</p>}
              <p className="whitespace-pre-wrap"><span className="sr-only">After: </span>+ {valueText(after)}</p>
            </div>)}
            {status.projects.length === 0 ? <p>No local project can review this collection.</p> : <div className="grid gap-1">
              <Label htmlFor={field}>{PROJECT}</Label>
              <select id={field} className="rounded border bg-background p-2" disabled={starting} value={picked ?? project ?? ""} onChange={(event) => { setPicked(event.target.value); setSubmitted(undefined); setBlockingJob(undefined); setStatus(null) }}>
                <option disabled value="">Choose a project</option>
                {status.projects.map((option) => <option key={option.id} value={option.id}>{option.label}</option>)}
              </select>
            </div>}
            {review && <div role="status" data-testid="placement-progress">
              {watchingOther && <p>{active ? "Another review is active. Its progress is shown below. This request has not started." : "The other review has ended."}</p>}
              <p>{upToDate ? "Up to date" : STATES[review.status]}</p>
              {review.status === "queued" && <p>The review waits for an idle session in the selected checkout with learning and shared memory enabled.</p>}
              <p>{review.preview && "Preview: "}{review.reviewed} of {review.total} reviewed · {review.moved} moved{(review.preview || review.proposed > 0) && ` · ${review.proposed} proposed`}</p>
              {(review.skipped > 0 || review.failed > 0) && <p>{review.skipped} skipped · {review.failed} failed</p>}
            </div>}
          </>}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>{review && !preview ? "Close" : "Not now"}</Button>
          {!active && !upToDate && <Button data-testid="placement-start" disabled={!project || starting || !!error} onClick={() => void start()}>{starting ? "Starting…" : REVIEW_PLACEMENT}</Button>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
