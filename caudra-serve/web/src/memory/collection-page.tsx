import { useId, useState } from "react"
import { useParams } from "@tanstack/react-router"
import { ArrowLeftIcon, PlusIcon, SearchIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { CollectionFields } from "#web/memory/collection-fields"
import { AudiencePreflight, audienceBroadens } from "#web/memory/audience-preflight"
import { MemoryLink, useMemoryNavigate } from "#web/memory/links"
import { collectionTitle, MoveDialog } from "#web/memory/move-dialog"
import { NewNoteDialog } from "#web/memory/new-note-dialog"
import { PlacementReviewDialog, REVIEW_PLACEMENT } from "#web/memory/placement-review"
import { matchingNotes, patchOf, useMemoryCollection, type MemoryCollectionPage } from "@/headless/use-memory-collection"
import { useMemoryBulk, type MemoryBulk } from "@/headless/use-memory-bulk"
import { HUB_MEMORY, type MemoryCollection, type MemoryNote, type MemoryOwner } from "@/memory/api"
import {
  BACK_TO_MEMORY,
  BULK_OUTCOMES,
  bulkSummary,
  byteSize,
  CLEAR_SELECTION,
  DELETE,
  DELETE_NOTE_DETAIL,
  deleteNotesTitle,
  FILTER_NOTES,
  LOADING_COLLECTION,
  LOCAL_BADGE,
  MEMORY_UNSUPPORTED,
  MOVE_TO,
  NEW_NOTE,
  NO_MATCH,
  NO_NOTES,
  NOTE_COLUMNS,
  noteCount,
  originLabel,
  RELOAD,
  SAVE,
  SAVING,
  selectAllNotes,
  selectedCount,
  selectNote,
  SENSITIVE,
  SETTINGS,
  SYNCED_DETAIL,
  SYNCED_FROM_HUB,
} from "@/memory/text"

const TIME = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" })

function NoteRow({ owner, collection, note, bulk, canWrite }: { owner: MemoryOwner; collection: string; note: MemoryNote; bulk: MemoryBulk; canWrite: boolean }) {
  return (
    <tr className="border-b last:border-0" data-testid="memory-note" data-name={note.name}>
      {canWrite && (
        <td className="w-8 py-2 align-top">
          <Checkbox checked={bulk.chosen.has(note.name)} onCheckedChange={(checked) => bulk.choose([note.name], checked === true)} aria-label={selectNote(note.name)} className="pointer-coarse:size-5" data-testid="memory-note-select" />
        </td>
      )}
      <td className="py-2 pr-3 align-top font-mono break-all"><MemoryLink owner={owner} collection={collection} note={note.name} testId="memory-note-link">{note.name}</MemoryLink></td>
      <td className="py-2 pr-3 align-top whitespace-nowrap text-muted-foreground">{byteSize(note.bytes)}</td>
      <td className="py-2 pr-3 align-top whitespace-nowrap text-muted-foreground">{TIME.format(note.updated_ms)}</td>
      <td className="py-2 align-top text-muted-foreground">{originLabel(note.origin)}</td>
    </tr>
  )
}

/** What the chosen notes can have done to them at once, stuck to the bottom while any is chosen. */
function SelectionBar({ bulk, onDelete }: { bulk: MemoryBulk; onDelete: () => void }) {
  const count = bulk.notes.length
  if (count === 0) return null
  return (
    <div role="region" aria-label={selectedCount(count)} className="sticky bottom-0 z-10 -mx-1 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid="memory-selection-bar">
      <div className="flex flex-wrap items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
        <span role="status" className="text-sm font-medium">{selectedCount(count)}</span>
        <Button size="sm" variant="ghost" onClick={bulk.clear} className="pointer-coarse:min-h-11">{CLEAR_SELECTION}</Button>
        <div className="ml-auto flex flex-wrap gap-2">
          <Button size="sm" variant="outline" onClick={bulk.startMove} className="pointer-coarse:min-h-11" data-testid="memory-bulk-move">{MOVE_TO}</Button>
          <Button size="sm" variant="destructive" onClick={onDelete} className="pointer-coarse:min-h-11" data-testid="memory-bulk-delete">{DELETE}</Button>
        </div>
      </div>
    </div>
  )
}

/** What the last bulk action did: a count per outcome, and each note it left alone with why. */
function BulkResults({ bulk }: { bulk: MemoryBulk }) {
  if (bulk.results.length === 0) return null
  const left = bulk.results.filter((result) => result.outcome !== "moved" && result.outcome !== "deleted")
  return (
    <Notice tone={left.length === 0 ? "info" : "warning"} data-testid="memory-bulk-results">
      <p role="status">{bulkSummary(bulk.results.map((result) => result.outcome))}</p>
      {left.length > 0 && (
        <ul>
          {left.map((result) => (
            <li key={result.name} data-testid="memory-bulk-result" data-name={result.name} data-outcome={result.outcome}>
              <span className="font-mono">{result.name}</span>: {result.detail ?? BULK_OUTCOMES[result.outcome]}
            </li>
          ))}
        </ul>
      )}
    </Notice>
  )
}

function Notes({ owner, page, bulk }: { owner: MemoryOwner; page: MemoryCollectionPage; bulk: MemoryBulk }) {
  const id = useId()
  const navigate = useMemoryNavigate(owner)
  const [query, setQuery] = useState("")
  const [creating, setCreating] = useState(false)
  const [deleting, setDeleting] = useState(false)
  const detail = page.detail!
  const shown = matchingNotes(detail.notes, query)
  const chosenShown = shown.filter((note) => bulk.chosen.has(note.name)).length
  return (
    <Section
      title={noteCount(detail.notes.length)}
      testId="memory-notes"
      actions={page.canWrite && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setCreating(true)} data-testid="memory-new-note-open">
          <PlusIcon />{NEW_NOTE}
        </Button>
      )}
    >
      <BulkResults bulk={bulk} />
      {bulk.failure && !bulk.moving && <Notice tone="danger" role="alert" data-testid="memory-bulk-failed">{bulk.failure}</Notice>}
      {detail.notes.length === 0 ? <EmptyState compact>{NO_NOTES}</EmptyState> : (
        <>
          <div className="relative">
            <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input type="search" aria-label={FILTER_NOTES} placeholder={FILTER_NOTES} value={query} onChange={(event) => setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="memory-note-filter" />
          </div>
          {shown.length === 0 ? <p className="text-sm text-muted-foreground">{NO_MATCH}</p> : (
            <div className="overflow-x-auto">
              <table className="w-full text-sm">
                <thead className="text-left text-xs text-muted-foreground">
                  <tr className="border-b">
                    {page.canWrite && (
                      <th className="w-8 py-1.5 font-normal">
                        <Checkbox id={`${id}-all`} checked={chosenShown === 0 ? false : chosenShown === shown.length ? true : "indeterminate"} onCheckedChange={() => bulk.choose(shown.map((note) => note.name), chosenShown < shown.length)} aria-label={selectAllNotes} data-testid="memory-note-select-all" />
                        <Label htmlFor={`${id}-all`} className="sr-only">{selectAllNotes}</Label>
                      </th>
                    )}
                    <th className="py-1.5 pr-3 font-normal">{NOTE_COLUMNS.name}</th>
                    <th className="py-1.5 pr-3 font-normal">{NOTE_COLUMNS.size}</th>
                    <th className="py-1.5 pr-3 font-normal">{NOTE_COLUMNS.updated}</th>
                    <th className="py-1.5 font-normal">{NOTE_COLUMNS.origin}</th>
                  </tr>
                </thead>
                <tbody>
                  {shown.map((note) => <NoteRow key={note.name} owner={owner} collection={detail.id} note={note} bulk={bulk} canWrite={page.canWrite} />)}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
      <SelectionBar bulk={bulk} onDelete={() => setDeleting(true)} />
      <MoveDialog bulk={bulk} from={detail.id} collections={page.catalog?.collections ?? []} />
      <ConfirmAction open={deleting} onOpenChange={setDeleting} title={deleteNotesTitle(bulk.notes.length)} detail={DELETE_NOTE_DETAIL} confirm={DELETE} onConfirm={() => void bulk.remove()} testId="memory-bulk-delete-confirm" />
      {creating && <NewNoteDialog owner={owner} collection={detail.id} onClose={() => setCreating(false)} onCreated={(name) => navigate.note(detail.id, name)} />}
    </Section>
  )
}

/** What a collection says, editable unless the machine mirrors it from a hub or the page may only read, saved at the
 * revision read. */
function Settings({ page }: { page: MemoryCollectionPage }) {
  const detail = page.detail!
  const [review, setReview] = useState<MemoryCollection | null>(null)
  const [confirming, setConfirming] = useState(false)
  const patch = patchOf(detail, page.form.draft)
  const save = async () => {
    const updated = await page.save()
    if (updated) setReview(updated)
  }
  const mirrored = detail.mirrored_from !== undefined
  const readOnly = !page.canWrite || mirrored
  return (
    <section aria-label={SETTINGS} className="flex flex-col gap-3" data-testid="memory-settings">
      {mirrored && <Notice tone="info" data-testid="memory-mirrored-notice">{SYNCED_DETAIL}</Notice>}
      <CollectionFields owner={page.owner} form={page.form} local={detail.kind === "local"} readOnly={readOnly} />
      {page.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="memory-settings-notice">{page.notice}</p>}
      {page.problem && (
        <Notice
          tone="danger"
          role="alert"
          data-testid="memory-settings-problem"
          action={page.stale && <Button size="sm" variant="outline" onClick={page.reload} className="pointer-coarse:min-h-11" data-testid="memory-settings-reload">{RELOAD}</Button>}
        >
          {page.problem}
        </Notice>
      )}
      {!readOnly && (
        <Button className="self-start pointer-coarse:min-h-11" disabled={!page.changed || page.saving} onClick={() => audienceBroadens(detail, patch) ? setConfirming(true) : void save()} data-testid="memory-settings-save">
          {page.saving ? SAVING : SAVE}
        </Button>
      )}
      {page.canWrite && <Button variant="outline" className="self-start pointer-coarse:min-h-11" onClick={() => setReview(detail)} data-testid="memory-review-placement">{REVIEW_PLACEMENT}</Button>}
      {review && <PlacementReviewDialog owner={page.owner} collection={review} onClose={() => setReview(null)} />}
      {confirming && <AudiencePreflight owner={page.owner} collection={detail} draft={patch} onApply={() => { setConfirming(false); void save() }} onClose={() => setConfirming(false)} />}
    </section>
  )
}

/** One collection of `owner`'s memory: what it says, and its notes, many at a time moved or deleted. */
export function CollectionView({ owner, id }: { owner: MemoryOwner; id: string }) {
  const page = useMemoryCollection(owner, id)
  const bulk = useMemoryBulk(owner, page)
  const navigate = useMemoryNavigate(owner)
  const { view, detail } = page
  const title = detail === null ? id : collectionTitle(detail)
  const badges = detail && (
    <div className="flex flex-wrap items-center gap-2">
      {detail.kind === "local" && <StatusPill size="sm" label={LOCAL_BADGE} data-testid="memory-local-badge" />}
      {detail.sensitive && <StatusPill size="sm" tone="warn" label={SENSITIVE} />}
      {detail.mirrored_from !== undefined && <StatusPill size="sm" tone="busy" label={SYNCED_FROM_HUB} data-testid="memory-mirrored" />}
    </div>
  )
  return (
    <div className="flex flex-col gap-4" data-testid="memory-collection-page" data-collection={id}>
      <Button size="sm" variant="ghost" className="self-start pointer-coarse:min-h-11" onClick={navigate.list} data-testid="memory-back">
        <ArrowLeftIcon />{BACK_TO_MEMORY}
      </Button>
      {owner === HUB_MEMORY ? <PageHeader title={title} topic="memory" /> : <h2 className="text-base font-semibold break-all">{title}</h2>}
      {badges}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_COLLECTION}</p>}
      {view.state === "unsupported" && <Notice tone="info">{MEMORY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="memory-collection-unreadable">{view.message}</Notice>}
      {detail !== null && (
        <>
          <Settings page={page} />
          <Notes owner={owner} page={page} bulk={bulk} />
        </>
      )}
    </div>
  )
}

/** The hub's collection the address names. */
export function HubCollectionPage() {
  const { collection } = useParams({ strict: false })
  return collection === undefined ? null : <CollectionView key={collection} owner={HUB_MEMORY} id={collection} />
}
