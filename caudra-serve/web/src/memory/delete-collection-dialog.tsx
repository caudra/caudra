import { useEffect, useId, useState } from "react"
import { Trash2Icon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { BusyIcon } from "#web/memory/busy-icon"
import { accessChange } from "@/headless/use-memory-bulk"
import { projectLabel, type MemoryProjects } from "@/headless/use-memory-collection"
import { memoryRefusal } from "@/headless/use-memory-collections"
import type { MemoryCatalog, MemoryCollection } from "@/memory/api"
import { destinations, moveThenDelete, previewDelete, type DeletePlan, type Destination } from "@/memory/delete-flow"
import {
  blockedBy,
  CANCEL,
  CHECKING_DESTINATIONS,
  CHOOSE_DESTINATION,
  collectionTitle,
  CONFIRMED_ONLY,
  DELETE,
  DELETE_CHANGED,
  DELETE_WITH_NOTES,
  deleted,
  deleteCollectionDetail,
  deleteNotesToo,
  deleteTitle,
  destinationText,
  gainAccess,
  localName,
  localTo,
  loseAccess,
  MOVE_AND_DELETE,
  MOVED_STAY,
  moveNotesTo,
  moveThenDeleteText,
  NO_DESTINATION,
  NOTES_CHOICE,
  PROJECT_MEMORY,
  projectAccess,
  READING_TARGET,
  SAME_NODES,
  UNVERIFIED_DELETE,
  whereShown,
} from "@/memory/text"
import { useApp } from "@/store"

const OPTION = "flex items-center gap-2 text-sm font-medium pointer-coarse:min-h-11"
const RADIO = "size-4 shrink-0 accent-primary"

/** Which projects see `collection`, each by name. */
const reach = (collection: MemoryCollection, catalog: MemoryCatalog, projects: MemoryProjects) =>
  collection.kind === "local"
    ? (collection.project === undefined ? PROJECT_MEMORY : localTo(localName(collection, catalog.collections)))
    : `${whereShown(collection, (id) => projectLabel(projects, id))}${collection.sensitive ? CONFIRMED_ONLY : ""}`

function MoveReview({ plan, catalog, projects }: { plan: DeletePlan; catalog: MemoryCatalog; projects: MemoryProjects }) {
  const { gain, lose } = accessChange(plan.source, plan.target)
  return (
    <div className="flex flex-col gap-1 break-words text-sm" data-testid="memory-delete-preview">
      <p>{moveThenDeleteText(plan.source.notes.length, collectionTitle(plan.target, catalog.collections))}</p>
      <p>{projectAccess(reach(plan.source, catalog, projects), reach(plan.target, catalog, projects))}</p>
      {gain.length > 0 && <p>{gainAccess(gain.map((node) => node.label))}</p>}
      {lose.length > 0 && <p>{loseAccess(lose.map((node) => node.label))}</p>}
      {gain.length + lose.length === 0 && <p>{SAME_NODES}</p>}
      {plan.collisions.length > 0 && <Notice tone="warning">{blockedBy(plan.collisions)}</Notice>}
    </div>
  )
}

interface Props {
  catalog: MemoryCatalog
  collection: MemoryCollection
  /** The machine's projects, which name where the notes show before and after a move. */
  projects: MemoryProjects
  error: string
  setError: (message: string) => void
  onClose: () => void
  onDeleted: (notice: string) => void
  /** Hears a delete refused, after which the collections read again. */
  onRefused: () => void
}

/** Deletes a shared collection in one confirm. Its notes either move to a collection the same checkout sees, whose
 * collisions and node access show once picked, or go with it. */
export function DeleteCollectionDialog({ catalog, collection, projects, error, setError, onClose, onDeleted, onRefused }: Props) {
  const client = useApp((state) => state.memoryClient)
  const id = useId()
  const [choice, setChoice] = useState<"move" | "delete" | null>(null)
  const [choices, setChoices] = useState<Destination[] | null>(null)
  const [index, setIndex] = useState("")
  const [plan, setPlan] = useState<DeletePlan | null>(null)
  const [busy, setBusy] = useState(false)
  const count = collection.note_count
  const moving = choice === "move"
  const picked = index === "" ? undefined : choices?.[Number(index)]

  useEffect(() => {
    if (count === 0) return
    const abort = new AbortController()
    void destinations(client, catalog, collection, abort.signal).then((options) => { if (!abort.signal.aborted) setChoices(options) }, (e: unknown) => { if (!abort.signal.aborted) setError(memoryRefusal(e)) })
    return () => abort.abort()
  }, [count, client, catalog, collection, setError])

  useEffect(() => {
    setPlan(null)
    if (picked === undefined) return
    let current = true
    void previewDelete(client, catalog.revision, collection, picked).then((read) => { if (current) setPlan(read) }, (e: unknown) => { if (current) setError(memoryRefusal(e)) })
    return () => { current = false }
  }, [picked, client, catalog.revision, collection, setError])

  const ready = count === 0 || choice === "delete" || (moving && plan !== null && plan.collisions.length === 0)
  const run = async () => {
    if (busy || !ready) return
    setBusy(true)
    setError("")
    try {
      if (moving && plan !== null) await moveThenDelete(client, plan)
      else {
        if (!collection.generation) throw new Error(UNVERIFIED_DELETE)
        await client.remove(collection.id, collection.revision, choice === "delete", collection.generation)
      }
      onDeleted(deleted(collection.id))
    } catch (e) {
      setPlan(null)
      setError(`${memoryRefusal(e, DELETE_CHANGED)}${moving ? ` ${MOVED_STAY}` : ""}`)
      onRefused()
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose() }}>
      <DialogContent className="sm:max-w-lg" data-testid="memory-delete">
        <DialogHeader>
          <DialogTitle>{deleteTitle(collection.id)}</DialogTitle>
          <DialogDescription>{deleteCollectionDetail(collection.members.map((member) => member.label))}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {count > 0 && (
            <fieldset disabled={busy} className="flex flex-col gap-3">
              <legend className="sr-only">{NOTES_CHOICE}</legend>
              <div className="flex flex-col gap-2">
                <label className={OPTION}>
                  <input type="radio" name={id} checked={moving} onChange={() => setChoice("move")} className={RADIO} data-testid="memory-delete-move-open" />
                  {moveNotesTo(count)}
                </label>
                <div className="flex flex-col gap-2 pl-6">
                  <Select value={index} disabled={busy || !choices?.length} onValueChange={(value) => { setChoice("move"); setIndex(value); setError("") }}>
                    <SelectTrigger aria-label={CHOOSE_DESTINATION} className="w-full pointer-coarse:min-h-11" data-testid="memory-delete-destination">
                      <SelectValue placeholder={CHOOSE_DESTINATION} />
                    </SelectTrigger>
                    <SelectContent>
                      {choices?.map((destination, at) => (
                        <SelectItem key={`${destination.project}/${destination.collection.id}`} value={String(at)}>{destinationText(collectionTitle(destination.collection, catalog.collections), destination.label)}</SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  {choices === null && !error && <p role="status" className="text-sm text-muted-foreground">{CHECKING_DESTINATIONS}</p>}
                  {choices?.length === 0 && <p className="text-sm text-muted-foreground">{NO_DESTINATION}</p>}
                  {moving && picked !== undefined && plan === null && !error && <p role="status" className="text-sm text-muted-foreground">{READING_TARGET}</p>}
                  {moving && plan !== null && <MoveReview plan={plan} catalog={catalog} projects={projects} />}
                </div>
              </div>
              <label className={OPTION}>
                <input type="radio" name={id} checked={choice === "delete"} onChange={() => setChoice("delete")} className={RADIO} data-testid="memory-delete-notes-too" />
                {deleteNotesToo(count)}
              </label>
            </fieldset>
          )}
          {error && <Notice tone="danger" role="alert">{error}</Notice>}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose} className="pointer-coarse:min-h-11"><XIcon />{CANCEL}</Button>
          <Button variant="destructive" disabled={busy || !ready} onClick={() => void run()} className="pointer-coarse:min-h-11" data-testid="memory-delete-confirm">
            <BusyIcon busy={busy} icon={Trash2Icon} />
            {moving ? MOVE_AND_DELETE : choice === "delete" ? DELETE_WITH_NOTES : DELETE}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
