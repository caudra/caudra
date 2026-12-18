import { useEffect, useState } from "react"
import { cn } from "cn"
import { ArchiveIcon, ArchiveRestoreIcon, ClipboardCopyIcon, Trash2Icon, XIcon } from "lucide-react"

import { CHANGES_LOST, DONT_SAVE, SAVE } from "#web/center/close-tabs"
import { Markdown } from "#web/chat/markdown"
import { RowMenu } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { copy } from "#web/lib/clipboard"
import { errorMessage } from "@/lib/error-message"
import type { Worktree } from "@/projects/api"
import type { workbenchClient } from "@/workbench/client"
import { staleCard, type Board, type BoardApi, type BoardCard } from "@/board/api"
import { CardLinks, useCardCommits } from "./card-links"
import { collapseCursors, DESCRIPTION_MAX_HEIGHT_CLASS, DescriptionEditor } from "./description-editor"
import { LabelInput } from "./label-input"
import { LabelChip } from "./lane"
import { cardMarkdown, COPIED_CARD, COPY_SOURCE } from "./markdown"
import { labelSuggestions, withLabel } from "./model"

export const SAVE_CHANGES = "Save changes to this card?"

type Draft = { title: string; description: string; labels: string[]; lane: string }
/** What a conflict holds back until the user picks a version: saving the
 * draft, or archiving or restoring the card. */
type Pending = { kind: "save" } | { kind: "archive"; archived: boolean }
/** What runs once the card closes, given the board a save answered, if it saved. */
type Leave = (saved: Board | null) => void

function draftOf(card: BoardCard): Draft {
  return { title: card.title, description: card.description, labels: card.labels, lane: card.lane }
}

/** Whether saving `draft`, with `label` still being typed, would change `card`. */
function unsaved(draft: Draft, label: string, card: BoardCard): boolean {
  const labels = withLabel(draft.labels, label)
  return draft.title !== card.title || draft.description !== card.description || draft.lane !== card.lane
    || labels.length !== card.labels.length || labels.some((item, index) => item !== card.labels[index])
}

type CardDialogProps = {
  card: BoardCard
  board: Board
  api: BoardApi
  client: ReturnType<typeof workbenchClient>
  tree: Worktree
  /** Shows the board a change answered. */
  apply: (board: Board) => void
  remove: (card: BoardCard) => void
  start: (card: BoardCard, fresh: boolean) => void
  close: () => void
}

/** Edits a card. A change refused because the card changed meanwhile keeps
 * the draft and shows the newer card, to take theirs or make the change
 * again over it. Links apply at once, apart from the draft. Leaving the card
 * with unsaved changes, by closing it or opening something from it, asks
 * first whether to save them, and so does leaving the page. */
export function CardDialog({ card, board, api, client, tree, apply, remove, start, close }: CardDialogProps) {
  const [base, setBase] = useState(card)
  const [draft, setDraft] = useState(() => draftOf(card))
  const [conflict, setConflict] = useState<{ newer: BoardCard; pending: Pending } | null>(null)
  const [leaving, setLeaving] = useState<{ then: Leave } | null>(null)
  const [label, setLabel] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const returnFocus = useFocusReturn(true)
  const commits = useCardCommits(api, card.id, board.clock, tree)
  const archived = base.archivedAt !== null
  const dirty = unsaved(draft, label, base)
  useEffect(() => {
    if (!dirty) return
    const ask = (event: BeforeUnloadEvent) => {
      event.preventDefault()
      event.returnValue = ""
    }
    window.addEventListener("beforeunload", ask)
    return () => window.removeEventListener("beforeunload", ask)
  }, [dirty])
  const edit = (fields: Partial<Draft>) => setDraft(current => ({ ...current, ...fields }))
  /** Makes `pending` against `against`, the card as last read, and on
   * success closes the card and runs `after`. */
  const run = (pending: Pending, against: BoardCard, mine: Draft = draft, after?: Leave) => {
    if (busy) return
    setBusy(true)
    setError(null)
    const change = pending.kind === "archive"
      ? api.updateCard(card.id, against.revision, { archived: pending.archived })
      : api.updateCard(card.id, against.revision, {
        title: mine.title, description: mine.description, labels: withLabel(mine.labels, label),
        lane: mine.lane === against.lane ? undefined : mine.lane,
      })
    change.then(board => { apply(board); close(); after?.(board) }, (failure: unknown) => {
      const newer = staleCard(failure)
      if (newer) setConflict({ newer, pending })
      else setError(errorMessage(failure))
    }).finally(() => setBusy(false))
  }
  const takeTheirs = (newer: BoardCard) => { setBase(newer); setDraft(draftOf(newer)); setConflict(null) }
  /** Makes the held-back change over `newer`. A draft that kept the lane it
   * started from takes the lane `newer` is in, so it never moves the card back. */
  const keepMine = ({ newer, pending }: { newer: BoardCard; pending: Pending }) => {
    const mine = draft.lane === base.lane ? { ...draft, lane: newer.lane } : draft
    setDraft(mine)
    setBase(newer)
    setConflict(null)
    run(pending, newer, mine)
  }
  /** Closes the card and runs `then`, asking first while changes are unsaved. */
  const leave = (then: Leave = () => undefined) => {
    if (busy) return
    if (dirty) return setLeaving({ then })
    close()
    then(null)
  }
  const discard = (then: Leave) => { setLeaving(null); close(); then(null) }
  const saveAndLeave = (then: Leave) => { setLeaving(null); run({ kind: "save" }, base, draft, then) }
  const addLabel = (added: string) => { edit({ labels: withLabel(draft.labels, added) }); setLabel("") }
  const copyCard = () => copy(cardMarkdown({ ...card, ...draft }, board.lanes, commits ?? []), COPIED_CARD, true, COPY_SOURCE)

  return <Dialog open onOpenChange={open => { if (!open) leave() }}>
    <DialogContent className="sm:max-w-xl" onCloseAutoFocus={returnFocus}
      onEscapeKeyDown={event => {
        if (collapseCursors(event.target) || (event.target instanceof Element && event.target.getAttribute("aria-expanded") === "true")) event.preventDefault()
      }}>
      <DialogForm onSubmit={event => { event.preventDefault(); run({ kind: "save" }, base) }}>
        <DialogHeader>
          <div className="flex items-center gap-1">
            <DialogTitle className="flex-1">Edit card</DialogTitle>
            <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label="Copy as Markdown" title="Copy as Markdown" onClick={copyCard}><ClipboardCopyIcon /></Button>
            <RowMenu label="Card actions" actions={[
              { label: archived ? "Unarchive" : "Archive", icon: archived ? ArchiveRestoreIcon : ArchiveIcon, disabled: busy, onSelect: () => run({ kind: "archive", archived: !archived }, base) },
              { label: "Delete…", icon: Trash2Icon, destructive: true, disabled: busy, movesFocus: true, onSelect: () => remove(base) },
            ]} />
          </div>
          <DialogDescription>{archived ? "Archived. Unarchive it to show it on the board again." : "Changes show on the board when you save."}</DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-4">
          {conflict && <div role="alert" className="space-y-2 rounded-md border border-amber-500/50 bg-amber-500/10 p-3 text-sm">
            <p>This card changed since you opened it. {conflict.pending.kind === "save" ? "Your draft is kept." : "Your change was not made."} The newer version:</p>
            <div className="space-y-1 rounded border bg-background p-2">
              <p className="font-medium break-words">{conflict.newer.title}</p>
              {conflict.newer.labels.length > 0 && <p className="flex flex-wrap gap-1">{conflict.newer.labels.map(item => <LabelChip key={item} label={item} />)}</p>}
              {conflict.newer.description && <p className="line-clamp-4 whitespace-pre-wrap break-words text-muted-foreground">{conflict.newer.description}</p>}
            </div>
            <div className="flex flex-wrap gap-2">
              <Button type="button" size="sm" variant="outline" disabled={busy} onClick={() => takeTheirs(conflict.newer)}>Use theirs</Button>
              <Button type="button" size="sm" disabled={busy} onClick={() => keepMine(conflict)}>Keep mine</Button>
            </div>
          </div>}
          <Input aria-label="Title" value={draft.title} required disabled={busy} onChange={event => edit({ title: event.target.value })} />
          <div className="flex flex-wrap items-center gap-2">
            <Select value={draft.lane} disabled={busy} onValueChange={lane => edit({ lane })}>
              <SelectTrigger aria-label="Lane" size="sm" className="min-w-32"><SelectValue /></SelectTrigger>
              <SelectContent>{board.lanes.map(lane => <SelectItem key={lane.id} value={lane.id}>{lane.name}</SelectItem>)}</SelectContent>
            </Select>
            <div className="contents" role="list" aria-label="Labels">
              {draft.labels.map(item => <span role="listitem" key={item} className="inline-flex items-center">
                <LabelChip label={item} className="pr-0.5" />
                <Button type="button" variant="ghost" size="icon-xs" className="pointer-coarse:size-11" aria-label={`Remove label ${item}`} disabled={busy} onClick={() => edit({ labels: draft.labels.filter(other => other !== item) })}><XIcon /></Button>
              </span>)}
            </div>
            <div className="min-w-40 flex-1">
              <LabelInput value={label} setValue={setLabel} suggestions={labelSuggestions(board.cards, draft.labels, label)} add={addLabel} disabled={busy} />
            </div>
          </div>
          <Tabs defaultValue="edit">
            <TabsList aria-label="Description">
              <TabsTrigger value="edit">Edit</TabsTrigger>
              <TabsTrigger value="preview">Preview</TabsTrigger>
            </TabsList>
            <TabsContent value="edit" forceMount className="data-[state=inactive]:hidden">
              <DescriptionEditor value={draft.description} disabled={busy} onChange={description => edit({ description })} />
            </TabsContent>
            <TabsContent value="preview" className={cn("min-h-40 overflow-y-auto rounded-md border p-3", DESCRIPTION_MAX_HEIGHT_CLASS)} data-testid="card-preview">
              {draft.description.trim() ? <Markdown text={draft.description} density="document" /> : <p className="text-sm text-muted-foreground">Nothing to preview.</p>}
            </TabsContent>
          </Tabs>
          <CardLinks card={card} commits={commits} api={api} client={client} tree={tree} apply={apply} leave={leave}
            start={fresh => leave(saved => start(saved?.cards.find(item => item.id === card.id) ?? card, fresh))} />
          {error && <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{error}</p>}
        </DialogBody>
        <DialogFooter className="gap-2">
          <Button type="button" variant="outline" className="min-h-11 sm:min-h-9" disabled={busy} onClick={() => leave()}>Cancel</Button>
          <Button type="submit" className="min-h-11 sm:min-h-9" disabled={busy || !draft.title.trim()}>{busy ? "Saving…" : SAVE}</Button>
        </DialogFooter>
      </DialogForm>
    </DialogContent>
    {leaving && <Dialog open onOpenChange={open => { if (!open) setLeaving(null) }}>
      <DialogContent showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>{SAVE_CHANGES}</DialogTitle>
          <DialogDescription>{CHANGES_LOST}</DialogDescription>
        </DialogHeader>
        <DialogFooter className="gap-2">
          <Button type="button" variant="outline" className="min-h-11 sm:min-h-9" onClick={() => setLeaving(null)}>Cancel</Button>
          <Button type="button" variant="destructive" className="min-h-11 sm:min-h-9" onClick={() => discard(leaving.then)}>{DONT_SAVE}</Button>
          <Button type="button" autoFocus className="min-h-11 sm:min-h-9" disabled={!draft.title.trim()} onClick={() => saveAndLeave(leaving.then)}>{SAVE}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>}
  </Dialog>
}
