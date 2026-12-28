import { useEffect, useId, useRef, useState, type ReactNode } from "react"
import { useParams } from "@tanstack/react-router"
import { ArrowLeftIcon, FolderInputIcon, LoaderCircleIcon, PencilIcon, PlusIcon, RotateCcwIcon, SaveIcon, ScanSearchIcon, SearchIcon, Trash2Icon, UsersIcon, XIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { ActivitySection, When } from "#web/memory/activity"
import { BusyIcon } from "#web/memory/busy-icon"
import { CollectionFields } from "#web/memory/collection-fields"
import { DeleteCollectionDialog } from "#web/memory/delete-collection-dialog"
import { MemoryLink, useMemoryMachine, useMemoryNavigate, useMemoryTab } from "#web/memory/links"
import { MembersDialog } from "#web/memory/members-dialog"
import { MoveDialog } from "#web/memory/move-dialog"
import { NewNoteDialog } from "#web/memory/new-note-dialog"
import { PlacementStrip } from "#web/memory/placement-review"
import { Highlighted, MemoryTopBar } from "#web/memory/quick-search"
import { WhereShown } from "#web/memory/where-shown"
import { ItemPlace, useItemMenu } from "#web/spaces/page-scope"
import { useMemoryBulk, type MemoryBulk } from "@/headless/use-memory-bulk"
import { draftOf, matchingNotes, patchOf, projectLabel, saveImpact, useMemoryCollection, useMemoryProjects, type MemoryCollectionPage, type MemoryProjects, type NoteMatch, type NoteOrder } from "@/headless/use-memory-collection"
import { useMemoryPlacement, type MemoryPlacement } from "@/headless/use-memory-placement"
import { COLLECTION_SEARCH_LIMIT, shownReply, useMemorySearch } from "@/headless/use-memory-search"
import { DEFAULT_COLLECTION, HUB_MEMORY, MAX_SEARCH_QUERY, type MemoryCollectionDetail, type MemoryOwner } from "@/memory/api"
import {
  ACTIONS,
  actionsFor,
  approxTokens,
  BACK_TO_MEMORY,
  BELONGS,
  BULK_OUTCOMES,
  bulkSummary,
  CANCEL,
  CLEAR_SELECTION,
  collectionLabel,
  collectionTitle,
  DELETE,
  deleteNoteDetail,
  deleteNotesTitle,
  deleteTitle,
  DESCRIPTION,
  EDIT,
  EXCLUDES,
  FILTER_NOTES_HINT,
  LOADING_COLLECTION,
  LOCAL_BADGE,
  MANAGE_NODES,
  MEMORY_UNSUPPORTED,
  MOVE_TO,
  NEW_NOTE,
  NO,
  NO_MATCH,
  NO_NOTES,
  NOT_SET,
  NOTE_COLUMNS,
  NOTE_ORDERS,
  noteCount,
  originLabel,
  RELOAD,
  REVIEW_PLACEMENT,
  RULES,
  SAVE,
  SAVE_STARTS_REVIEW,
  SAVING,
  SEARCH_NOTES,
  SEARCH_NOTES_HINT,
  SEARCHING_TEXT,
  selectAllNotes,
  selectedCount,
  selectNote,
  SENSITIVE,
  SHOWN,
  SORT_NOTES,
  SYNCED_DETAIL,
  SYNCED_FROM_HUB,
  TEXT_MATCHES_LIMITED,
  YES,
} from "@/memory/text"

/** One note of the table: its name, and under it where a search of the contents found the query. */
function NoteRow({ owner, collection, row: { note, match }, bulk, canWrite, onDelete }: { owner: MemoryOwner; collection: string; row: NoteMatch; bulk: MemoryBulk; canWrite: boolean; onDelete: () => void }) {
  return (
    <tr className="border-b last:border-0" data-testid="memory-note" data-name={note.name}>
      {canWrite && (
        <td className="w-8 py-2 align-top pointer-coarse:w-11 pointer-coarse:py-3">
          <Checkbox checked={bulk.chosen.has(note.name)} onCheckedChange={(checked) => bulk.choose([note.name], checked === true)} aria-label={selectNote(note.name)} className="pointer-coarse:size-5" data-testid="memory-note-select" />
        </td>
      )}
      <td className="py-2 pr-3 align-top">
        <MemoryLink owner={owner} collection={collection} note={note.name} testId="memory-note-link"><span className="font-mono break-all">{note.name}</span></MemoryLink>
        {match !== null && match.field !== "name" && (
          <p className="mt-0.5 line-clamp-2 text-xs break-words text-muted-foreground" data-testid="memory-note-match" data-field={match.field}>
            <Highlighted text={match.text} highlights={match.highlights} />
          </p>
        )}
      </td>
      <td className="py-2 pr-3 align-top whitespace-nowrap text-muted-foreground tabular-nums max-sm:hidden">{approxTokens(note.tokens)}</td>
      <td className="py-2 pr-3 align-top whitespace-nowrap text-muted-foreground"><When at={note.updated_ms} /></td>
      <td className="py-2 pr-1 align-top text-muted-foreground max-sm:hidden">{originLabel(note.origin)}</td>
      {canWrite && (
        <td className="w-8 py-1 align-top">
          <RowMenu
            label={actionsFor(note.name)}
            actions={[
              { label: MOVE_TO, icon: FolderInputIcon, movesFocus: true, onSelect: () => bulk.startMove([note.name]), testId: "memory-note-row-move" },
              { label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: onDelete, testId: "memory-note-row-delete" },
            ]}
          />
        </td>
      )}
    </tr>
  )
}

/** What the chosen notes can have done to them at once, stuck to the bottom while any is chosen. */
function SelectionBar({ bulk, onDelete }: { bulk: MemoryBulk; onDelete: () => void }) {
  const count = bulk.selected.length
  if (count === 0) return null
  return (
    <div role="region" aria-label={selectedCount(count)} className="sticky bottom-0 z-10 -mx-1 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid="memory-selection-bar">
      <div className="flex flex-wrap items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
        <span role="status" className="text-sm font-medium">{selectedCount(count)}</span>
        <Button size="sm" variant="ghost" onClick={bulk.clear} className="pointer-coarse:min-h-11"><XIcon />{CLEAR_SELECTION}</Button>
        <div className="ml-auto flex flex-wrap gap-2">
          <Button size="sm" variant="outline" onClick={() => bulk.startMove(bulk.selected.map((note) => note.name))} className="pointer-coarse:min-h-11" data-testid="memory-bulk-move"><FolderInputIcon />{MOVE_TO}</Button>
          <Button size="sm" variant="destructive" onClick={onDelete} className="pointer-coarse:min-h-11" data-testid="memory-bulk-delete"><Trash2Icon />{DELETE}</Button>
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
  const machine = useMemoryMachine(owner)
  const navigate = useMemoryNavigate(owner)
  const [query, setQuery] = useState("")
  const [order, setOrder] = useState<NoteOrder>("updated")
  const [creating, setCreating] = useState(false)
  const [deleting, setDeleting] = useState<readonly string[]>([])
  const detail = page.detail!
  const search = useMemorySearch(owner, query, { collection: detail.id, limit: COLLECTION_SEARCH_LIMIT })
  const reply = shownReply(search)
  const shown = matchingNotes(detail.notes, query, order, reply?.notes)
  const searching = search.state === "loading"
  const chosenShown = shown.filter(({ note }) => bulk.chosen.has(note.name)).length
  const field = useRef<HTMLInputElement>(null)
  // A search typed far down the list can shorten it so much that it ends above the view, and the field with it.
  useEffect(() => {
    if (document.activeElement === field.current) field.current?.scrollIntoView({ block: "nearest" })
  }, [shown.length])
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
      {bulk.failure && <Notice tone="danger" role="alert" data-testid="memory-bulk-failed">{bulk.failure}</Notice>}
      {detail.notes.length === 0 ? <EmptyState compact>{NO_NOTES}</EmptyState> : (
        <>
          <Sticky className="-mx-4 -mt-1 -mb-1.25 flex flex-wrap items-center gap-2 px-4 py-1">
            {page.canWrite && (
              <>
                <Checkbox id={`${id}-all`} disabled={shown.length === 0} checked={chosenShown === 0 ? false : chosenShown === shown.length ? true : "indeterminate"} onCheckedChange={() => bulk.choose(shown.map(({ note }) => note.name), chosenShown < shown.length)} aria-label={selectAllNotes} className="pointer-coarse:size-5" data-testid="memory-note-select-all" />
                <Label htmlFor={`${id}-all`} className="sr-only">{selectAllNotes}</Label>
              </>
            )}
            <div className="relative min-w-40 flex-1">
              <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
              <Input ref={field} type="search" aria-label={SEARCH_NOTES} placeholder={search.state === "unsupported" ? FILTER_NOTES_HINT : SEARCH_NOTES_HINT} maxLength={MAX_SEARCH_QUERY} value={query} onChange={(event) => setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="memory-note-filter" />
              {searching && <LoaderCircleIcon aria-hidden className="pointer-events-none absolute top-1/2 right-8 size-4 -translate-y-1/2 animate-spin text-muted-foreground motion-reduce:animate-none" />}
            </div>
            <Select value={order} onValueChange={(picked) => setOrder(picked as NoteOrder)}>
              <SelectTrigger aria-label={SORT_NOTES} className="w-40 max-sm:w-32 pointer-coarse:min-h-11" data-testid="memory-note-sort">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {Object.entries(NOTE_ORDERS).map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
              </SelectContent>
            </Select>
          </Sticky>
          {search.state === "failed" && <Notice tone="warning" data-testid="memory-note-search-failed">{search.message}</Notice>}
          {reply?.truncated && <p className="text-xs text-muted-foreground" data-testid="memory-note-search-limited">{TEXT_MATCHES_LIMITED}</p>}
          {shown.length === 0 ? <p role="status" className="text-sm text-muted-foreground" data-testid="memory-note-none">{searching ? SEARCHING_TEXT : NO_MATCH}</p> : (
            <div className="relative overflow-x-auto">
              <table className="w-full text-sm">
                <thead className="text-left text-xs text-muted-foreground">
                  <tr className="border-b">
                    {page.canWrite && <td className="w-8 pointer-coarse:w-11" />}
                    <th className="py-1.5 pr-3 font-normal">{NOTE_COLUMNS.name}</th>
                    <th className="py-1.5 pr-3 font-normal max-sm:hidden">{NOTE_COLUMNS.tokens}</th>
                    <th className="py-1.5 pr-3 font-normal">{NOTE_COLUMNS.updated}</th>
                    <th className="py-1.5 font-normal max-sm:hidden">{NOTE_COLUMNS.origin}</th>
                    {page.canWrite && <th className="w-8"><span className="sr-only">{ACTIONS}</span></th>}
                  </tr>
                </thead>
                <tbody>
                  {shown.map((row) => <NoteRow key={row.note.name} owner={owner} collection={detail.id} row={row} bulk={bulk} canWrite={page.canWrite} onDelete={() => setDeleting([row.note.name])} />)}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
      <SelectionBar bulk={bulk} onDelete={() => setDeleting(bulk.selected.map((note) => note.name))} />
      <MoveDialog move={bulk.move} from={detail.id} collections={page.catalog?.collections ?? []} />
      <ConfirmAction
        open={deleting.length > 0}
        onOpenChange={(open) => { if (!open) setDeleting([]) }}
        title={deleting.length === 1 ? deleteTitle(deleting[0]!) : deleteNotesTitle(deleting.length)}
        detail={deleteNoteDetail(machine, detail.id)}
        confirm={DELETE}
        onConfirm={() => void bulk.remove(deleting)}
        testId="memory-bulk-delete-confirm"
      />
      {creating && <NewNoteDialog owner={owner} collection={detail.id} onClose={() => setCreating(false)} onCreated={(name) => navigate.note(detail.id, name)} />}
    </Section>
  )
}

/** What a collection says, read-only: its text, and for a shared one whether it is sensitive and where it shows. */
function RulesView({ detail, projects }: { detail: MemoryCollectionDetail; projects: MemoryProjects }) {
  const rules: [string, string, ReactNode][] = [
    ["description", DESCRIPTION, detail.description],
    ["belongs", BELONGS, detail.belongs],
    ["excludes", EXCLUDES, detail.excludes],
    ...(detail.kind === "shared" ? [["sensitive", SENSITIVE, detail.sensitive ? YES : NO], ["shown", SHOWN, <WhereShown collection={detail} projects={projects} />]] as [string, string, ReactNode][] : []),
  ]
  return (
    <dl className="grid gap-x-4 gap-y-2 text-sm sm:grid-cols-[max-content_1fr]">
      {rules.map(([key, label, value]) => (
        <div key={key} className="contents">
          <dt className="text-muted-foreground">{label}</dt>
          <dd className={value ? "break-words whitespace-pre-wrap" : "text-muted-foreground"} data-testid={`memory-rule-${key}`}>{value || NOT_SET}</dd>
        </div>
      ))}
    </dl>
  )
}

/** What a collection says, shown read-only, and edited in place unless the machine mirrors it from a hub or the page
 * may only read. A save goes at the revision read, says what it shows the notes already there to, and starts a note
 * placement review. */
function Rules({ page, placement, projects }: { page: MemoryCollectionPage; placement: MemoryPlacement; projects: MemoryProjects }) {
  const id = useId()
  const detail = page.detail!
  const [editing, setEditing] = useState(false)
  const mirrored = detail.mirrored_from !== undefined
  const editable = page.canWrite && !mirrored
  const impact = saveImpact(detail, patchOf(detail, page.form.draft), (id) => projectLabel(projects, id))
  const cancel = () => {
    page.form.reset(draftOf(detail))
    setEditing(false)
  }
  const save = async () => {
    const updated = await page.save()
    if (updated === undefined) return
    setEditing(false)
    void placement.start(updated.revision)
  }
  return (
    <Section
      title={RULES}
      testId="memory-settings"
      actions={editable && !editing && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setEditing(true)} data-testid="memory-rules-edit">
          <PencilIcon />{EDIT}
        </Button>
      )}
    >
      <div className="flex flex-col gap-3 pt-1">
        {mirrored && <Notice tone="info" data-testid="memory-mirrored-notice">{SYNCED_DETAIL}</Notice>}
        {editing ? <CollectionFields projects={projects} form={page.form} local={detail.kind === "local"} readOnly={false} /> : <RulesView detail={detail} projects={projects} />}
        {page.problem && (
          <Notice
            tone="danger"
            role="alert"
            data-testid="memory-settings-problem"
            action={page.stale && <Button size="sm" variant="outline" onClick={page.reload} className="pointer-coarse:min-h-11" data-testid="memory-settings-reload"><RotateCcwIcon />{RELOAD}</Button>}
          >
            {page.problem}
          </Notice>
        )}
        {editing && (
          <div className="flex flex-col gap-2">
            {page.changed && (
              <p id={`${id}-impact`} role="status" className="text-sm text-muted-foreground" data-testid="memory-save-impact">
                {impact && <span className="font-medium text-foreground">{impact} </span>}{SAVE_STARTS_REVIEW}
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              <Button disabled={!page.changed || page.saving} onClick={() => void save()} aria-describedby={page.changed ? `${id}-impact` : undefined} className="pointer-coarse:min-h-11" data-testid="memory-settings-save">
                <BusyIcon busy={page.saving} icon={SaveIcon} />{page.saving ? SAVING : SAVE}
              </Button>
              <Button variant="outline" disabled={page.saving} onClick={cancel} className="pointer-coarse:min-h-11" data-testid="memory-rules-cancel"><XIcon />{CANCEL}</Button>
            </div>
          </div>
        )}
      </div>
    </Section>
  )
}

/** One collection of `owner`'s memory: where its note placement review stands, what it says, its notes, one or many
 * at a time moved or deleted, and what happened to them. */
export function CollectionView({ owner, id }: { owner: MemoryOwner; id: string }) {
  const tab = useMemoryTab(owner)
  const page = useMemoryCollection(owner, id)
  const bulk = useMemoryBulk(owner, page)
  const placement = useMemoryPlacement(owner, id, page.detail?.revision ?? null, page.reload)
  const projects = useMemoryProjects(owner)
  const navigate = useMemoryNavigate(owner)
  const inSpaces = useItemMenu()
  const [managing, setManaging] = useState(false)
  const [deleting, setDeleting] = useState(false)
  const [deleteError, setDeleteError] = useState("")
  const { view, detail, catalog } = page
  const title = detail === null ? collectionLabel(id, catalog?.collections ?? []) : collectionTitle(detail, catalog?.collections)
  const shareable = owner === HUB_MEMORY && page.canWrite && detail?.kind === "shared" && detail.mirrored_from === undefined
  const menu: RowAction[] = shareable ? [
    ...inSpaces.actions("memory", detail.id),
    ...(detail.id === DEFAULT_COLLECTION ? [] : [{ label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: () => { setDeleteError(""); setDeleting(true) }, testId: "memory-delete-collection" }]),
  ] : []
  const actions = detail !== null && page.canWrite && (
    <>
      <Button size="sm" variant="outline" disabled={placement.starting || placement.active} onClick={() => void placement.start()} className="pointer-coarse:min-h-11" data-testid="memory-review-placement">
        <BusyIcon busy={placement.starting} icon={ScanSearchIcon} />{REVIEW_PLACEMENT}
      </Button>
      {shareable && (
        <Button size="sm" variant="outline" onClick={() => setManaging(true)} className="pointer-coarse:min-h-11" data-testid="memory-manage-nodes">
          <UsersIcon />{MANAGE_NODES}
        </Button>
      )}
      {menu.length > 0 && <RowMenu label={actionsFor(detail.id)} actions={menu} />}
    </>
  )
  return (
    <div className="flex flex-col gap-4" data-testid="memory-collection-page" data-collection={id}>
      <MemoryTopBar owner={owner} collections={catalog?.collections ?? []}>
        <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => navigate.list(tab)} data-testid="memory-back">
          <ArrowLeftIcon />{BACK_TO_MEMORY}
        </Button>
      </MemoryTopBar>
      {owner === HUB_MEMORY ? <PageHeader title={title} topic="memory" actions={actions} /> : (
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="text-base font-semibold break-all">{title}</h2>
          <div className="ml-auto flex flex-wrap items-center gap-2">{actions}</div>
        </div>
      )}
      {detail && (
        <div className="flex flex-wrap items-center gap-2 empty:hidden">
          {owner === HUB_MEMORY && detail.kind === "shared" && <ItemPlace kind="memory" id={detail.id} />}
          {detail.kind === "local" && <StatusPill size="sm" label={LOCAL_BADGE} data-testid="memory-local-badge" />}
          {detail.sensitive && <StatusPill size="sm" tone="warn" label={SENSITIVE} />}
          {detail.mirrored_from !== undefined && <StatusPill size="sm" tone="busy" label={SYNCED_FROM_HUB} data-testid="memory-mirrored" />}
        </div>
      )}
      {page.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="memory-settings-notice">{page.notice}</p>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_COLLECTION}</p>}
      {view.state === "unsupported" && <Notice tone="info">{MEMORY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="memory-collection-unreadable">{view.message}</Notice>}
      {detail !== null && (
        <>
          {page.canWrite && <PlacementStrip placement={placement} />}
          <Rules page={page} placement={placement} projects={projects} />
          <Notes owner={owner} page={page} bulk={bulk} />
          <ActivitySection owner={owner} collection={detail.id} collections={catalog?.collections ?? []} refresh={detail} />
        </>
      )}
      {inSpaces.dialogs}
      {managing && detail && (
        <MembersDialog
          collection={detail}
          onClose={() => setManaging(false)}
          onChanged={(notice) => {
            page.setNotice(notice)
            page.reload()
          }}
        />
      )}
      {deleting && detail && catalog && (
        <DeleteCollectionDialog
          key={JSON.stringify([catalog.revision, detail.revision, detail.note_count])}
          catalog={catalog}
          collection={detail}
          projects={projects}
          error={deleteError}
          setError={setDeleteError}
          onClose={() => setDeleting(false)}
          onDeleted={(notice) => navigate.list("shared", notice)}
          onRefused={page.reload}
        />
      )}
    </div>
  )
}

/** The hub's collection the address names. */
export function HubCollectionPage() {
  const { collection } = useParams({ strict: false })
  return collection === undefined ? null : <CollectionView key={collection} owner={HUB_MEMORY} id={collection} />
}
