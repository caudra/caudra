import { useEffect, useId, useRef, useState, useSyncExternalStore, type KeyboardEvent, type ReactNode } from "react"
import { ChevronDownIcon, PlusIcon, SendIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { menuParts, type MenuKind } from "#web/components/ui/menu-parts"
import { Input } from "#web/components/ui/input"
import { Popover, PopoverAnchor, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import {
  attachmentsWaiting,
  defaultProject,
  GROUP_LABELS,
  NEW_SESSION,
  noLongerAvailable,
  projectChoices,
  SEARCH_SESSIONS,
  TARGET_GROUPS,
  type Candidate,
  type Linked,
  type Prepare,
  type SessionPlace,
} from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { usePickerRows } from "@/sessions/use-candidates"
import { useKept } from "@/lib/use-kept"
import { PLACE_SEPARATOR } from "@/projects/api"
import { SpaceLine } from "#web/spaces/space-line"
import { candidatePlace, openingSpace } from "@/spaces/place"
import { placeInSpace, spaceBefore } from "@/spaces/text"
import { useApp } from "@/store"
import { useSendTo, type SendTo, type SendToOptions } from "./use-send-to"

export const CHOOSE_SESSION = "Choose session…"
export const ADD_TO_SESSION = "Add to session"
export const PICKER_TITLE = "Add to a session"
export const PICKER_DESCRIPTION = "The session you pick is used next time too."
export const NEW_SESSION_PROJECT = "Project for the new session"
export const CHOOSE_PROJECT = "Choose a project"
/** What a source adds when it adds only what is selected in it. */
export const SELECTION = "selection"
/** How many sessions the submenu lists before Choose session. */
export const MAX_MENU_SESSIONS = 5
const NO_CHOICES: SessionPlace[] = []
const NOT_LINKED: readonly Linked[] = []
const NO_OPTIONS: SendToOptions = {}

/** What adds `what`, or the whole source, to `target`, or to a session the picker asks for without one. */
export function addToLabel(target: Pick<Candidate, "title"> | null, what?: string): string {
  return `Add ${what === undefined ? "" : `${what} `}to ${target === null ? "session" : target.title}`
}

export function newSessionLabel(place?: string | null): string {
  return place ? `${NEW_SESSION} in ${place}` : `${NEW_SESSION} in`
}

/** The waiting attachments `id`'s draft holds, as a row says it. */
function useWaiting(id: string): string | null {
  const count = useApp((state) => state.drafts[id]?.attachments.length ?? 0)
  return count > 0 ? attachmentsWaiting(count) : null
}

/** The element to give the focus back to once a picker opened from it closes: the trigger of the
 * menu it was chosen in, through any submenus, else what has the focus. */
export function invoker(): HTMLElement | null {
  let element = document.activeElement instanceof HTMLElement ? document.activeElement : null
  for (let menu = element?.closest<HTMLElement>('[role="menu"]'); menu; menu = element?.closest<HTMLElement>('[role="menu"]')) {
    const labelled = menu.getAttribute("aria-labelledby")
    element = labelled === null ? null : document.getElementById(labelled)
  }
  return element
}

function CandidateRow({ candidate, id, selected, onPick, onHover }: { candidate: Candidate; id: string; selected: boolean; onPick: () => void; onHover: () => void }) {
  const { space, place, machine } = useApp(useShallow((state) => candidatePlace(state, candidate)))
  const waiting = useWaiting(candidate.id)
  const { reasons } = candidate
  const rest = [...(space === null ? reasons : []), place, machine, waiting].filter((part) => part !== null).join(PLACE_SEPARATOR)
  return (
    <button
      type="button"
      role="option"
      id={id}
      aria-selected={selected}
      tabIndex={-1}
      data-session-id={candidate.id}
      className="flex min-h-11 w-full flex-col items-start rounded-md px-3 py-1.5 text-left text-sm aria-selected:bg-accent sm:min-h-9"
      onPointerMove={onHover}
      onClick={onPick}
    >
      <span className="w-full truncate">{candidate.title}</span>
      <SpaceLine className="w-full text-xs text-muted-foreground" space={space && [...reasons, space].join(PLACE_SEPARATOR)} rest={rest} />
    </button>
  )
}

/** The picker's body: a search field over every session the source can add to, by group, with
 * what servers find beyond them, and below them a button that starts a session. In the search
 * field, arrow keys move, Enter picks, and Ctrl or Cmd+Enter starts a session. */
export function SessionPickerBody({ sendTo, pick, start }: { sendTo: SendTo; pick: (to: Candidate) => void; start: (place: SessionPlace) => void }) {
  const [query, setQuery] = useState("")
  const [selection, setSelection] = useState(0)
  const prefix = useId()
  const list = useRef<HTMLDivElement>(null)
  const choices = useApp(useKept((state) => (sendTo.place === null ? projectChoices(state) : NO_CHOICES)))
  const fallback = useApp((state) => defaultProject(state, choices))
  const [project, setProject] = useState<string | null>(null)
  const place = sendTo.place ?? choices.find((choice) => placeKey(choice) === project) ?? fallback
  const space = useApp((state) => place && spaceBefore(state.spaces, openingSpace(state, place.node, place.root)))
  const { rows, status } = usePickerRows(query, sendTo.candidates, sendTo.options.except)
  const selected = Math.min(selection, rows.length - 1)
  const optionId = (index: number) => `${prefix}-${index}`
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" })
  }, [selected])
  const startHere = () => {
    if (place !== null) start(place)
  }
  const keydown = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing) return
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      setSelection(Math.max(0, Math.min(rows.length - 1, selected + (event.key === "ArrowDown" ? 1 : -1))))
    } else if (event.key === "Enter") {
      event.preventDefault()
      const row = rows[selected]
      if (event.metaKey || event.ctrlKey) startHere()
      else if (row !== undefined) pick(row)
    }
  }
  return (
    <div className="flex min-h-0 flex-col gap-2">
      <Input
        autoFocus
        role="combobox"
        aria-expanded
        aria-controls={`${prefix}-list`}
        aria-activedescendant={rows.length > 0 ? optionId(selected) : undefined}
        aria-autocomplete="list"
        aria-label={SEARCH_SESSIONS}
        placeholder={SEARCH_SESSIONS}
        value={query}
        autoCapitalize="none"
        autoCorrect="off"
        autoComplete="off"
        spellCheck={false}
        onKeyDown={keydown}
        onChange={(event) => {
          setQuery(event.target.value)
          setSelection(0)
        }}
      />
      {sendTo.lost && <p className="px-3 text-sm text-muted-foreground">{noLongerAvailable(sendTo.lost.title)}</p>}
      <div className="flex min-h-0 flex-1 flex-col overflow-y-auto overscroll-contain">
        <div ref={list} id={`${prefix}-list`} role="listbox" aria-label={PICKER_TITLE}>
          {TARGET_GROUPS.map((group) => {
            const grouped = rows.flatMap((row, index) => (row.group === group ? [{ row, index }] : []))
            if (grouped.length === 0) return null
            return (
              <div key={group} role="group" aria-labelledby={`${prefix}-${group}`}>
                <div id={`${prefix}-${group}`} className="px-3 pt-2 pb-1 text-xs font-medium text-muted-foreground">
                  {GROUP_LABELS[group]}
                </div>
                {grouped.map(({ row, index }) => (
                  <CandidateRow key={row.id} candidate={row} id={optionId(index)} selected={index === selected} onPick={() => pick(row)} onHover={() => setSelection(index)} />
                ))}
              </div>
            )
          })}
        </div>
        {status && (
          <p role="status" className="px-3 py-2 text-sm text-muted-foreground">
            {status}
          </p>
        )}
      </div>
      <div className="flex items-center gap-2 border-t pt-1">
        <button
          type="button"
          disabled={place === null}
          className="flex min-h-11 min-w-0 flex-1 items-center gap-2 rounded-md px-3 text-left text-sm hover:bg-accent focus-visible:bg-accent focus-visible:outline-none disabled:opacity-50 sm:min-h-9 [&_svg]:size-4 [&_svg]:shrink-0"
          onClick={startHere}
        >
          <PlusIcon aria-hidden />
          {space && sendTo.place ? <SpaceLine space={newSessionLabel(space)} rest={sendTo.place.name} /> : <span className="truncate">{newSessionLabel(space ?? sendTo.place?.name)}</span>}
        </button>
        {sendTo.place === null && (
          <select
            aria-label={NEW_SESSION_PROJECT}
            className="h-9 max-w-1/2 rounded-md border bg-background px-2 text-sm pointer-coarse:min-h-11"
            value={place === null ? "" : placeKey(place)}
            onChange={(event) => setProject(event.target.value)}
          >
            {place === null && choices.length > 0 && <option value="">{CHOOSE_PROJECT}</option>}
            {choices.map((choice) => (
              <option key={placeKey(choice)} value={placeKey(choice)}>
                {choice.name}
              </option>
            ))}
          </select>
        )}
      </div>
    </div>
  )
}

function placeKey(place: SessionPlace): string {
  return `${place.node}\n${place.root}`
}

/** The picker over `anchor` on a wide screen, as a dialog without one, and as a bottom sheet on a
 * phone. Picking a session sends what `build` makes there, then calls `onSent`, or only chooses it
 * without `build`. With `anchor`, a {@link PopoverTrigger} inside it opens and closes the picker and
 * takes the focus back; otherwise `returnTo` names where the focus goes once it closes. */
export function SessionPicker({
  sendTo,
  build,
  onSent,
  open,
  setOpen,
  anchor,
  returnTo,
}: {
  sendTo: SendTo
  build?: Prepare
  onSent?: () => void
  open: boolean
  setOpen: (open: boolean) => void
  anchor?: ReactNode
  returnTo?: () => HTMLElement | null
}) {
  const phone = usePhoneLayout()
  const giveBack = (event: Event) => {
    const element = returnTo?.()
    if (!element?.isConnected) return
    event.preventDefault()
    element.focus()
  }
  const body = (
    <SessionPickerBody
      sendTo={sendTo}
      pick={(to) => {
        setOpen(false)
        if (build) void sendTo.sendPrepared(build, { to }).then((sent) => sent && onSent?.())
        else sendTo.choose(to)
      }}
      start={(place) => {
        setOpen(false)
        void sendTo.newSession(place, build).then((sent) => sent && build && onSent?.())
      }}
    />
  )
  const sheet = phone && (
    <Sheet open={open} onOpenChange={setOpen}>
      <SheetContent side="bottom" className="max-h-[85dvh] gap-2 pb-[max(1rem,env(safe-area-inset-bottom))]" onCloseAutoFocus={giveBack}>
        <SheetHeader className="pb-0">
          <SheetTitle>{PICKER_TITLE}</SheetTitle>
          <SheetDescription>{PICKER_DESCRIPTION}</SheetDescription>
        </SheetHeader>
        <div className="flex min-h-0 flex-col px-4">{body}</div>
      </SheetContent>
    </Sheet>
  )
  if (anchor === undefined) {
    return (
      sheet || (
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogContent className="flex max-h-[85dvh] flex-col sm:max-w-md" onCloseAutoFocus={giveBack}>
            <DialogHeader>
              <DialogTitle>{PICKER_TITLE}</DialogTitle>
              <DialogDescription>{PICKER_DESCRIPTION}</DialogDescription>
            </DialogHeader>
            {body}
          </DialogContent>
        </Dialog>
      )
    )
  }
  return (
    <Popover open={open && !phone} onOpenChange={setOpen}>
      <PopoverAnchor asChild>{anchor}</PopoverAnchor>
      {sheet || (
        <PopoverContent align="end" aria-label={PICKER_TITLE} className="max-h-[min(32rem,var(--radix-popover-content-available-height))] w-96 max-w-[calc(100vw-1rem)]">
          {body}
        </PopoverContent>
      )}
    </Popover>
  )
}

/** "Add ‹what› to ‹session›", which adds what `build` makes in one click, and a chevron beside it
 * that opens the picker. Without a session to add to, the button opens the picker too. `media`
 * draws both as a media toolbar's buttons. */
export function SendToSession({
  sendTo,
  build,
  what,
  onSent,
  disabled,
  media,
}: {
  sendTo: SendTo
  build: Prepare
  what?: string
  onSent?: () => void
  disabled?: boolean
  media?: boolean
}) {
  const [open, setOpen] = useState(false)
  const chevron = useRef<HTMLButtonElement>(null)
  const label = addToLabel(sendTo.target, what)
  const place = useApp(useShallow((state) => sendTo.target && candidatePlace(state, sendTo.target)))
  const destination = place && [place.space, place.place, place.machine].filter(Boolean).join(PLACE_SEPARATOR)
  const title = destination ? `${label}\n${destination}` : label
  const add = () => {
    if (sendTo.target) void sendTo.sendPrepared(build).then((sent) => sent && onSent?.())
    else setOpen(true)
  }
  const chevronProps = { ref: chevron, "aria-label": CHOOSE_SESSION, title: CHOOSE_SESSION, "aria-haspopup": "dialog", disabled } as const
  return (
    <SessionPicker
      sendTo={sendTo}
      build={build}
      onSent={onSent}
      open={open}
      setOpen={setOpen}
      returnTo={() => chevron.current}
      anchor={
        <div role="group" aria-label={ADD_TO_SESSION} className="inline-flex min-w-0">
          {media ? (
            <>
              <button type="button" className="media-action min-w-0 rounded-r-none" title={title} aria-description={destination || undefined} disabled={disabled} onClick={add}>
                <SendIcon aria-hidden className="size-4 shrink-0" />
                <span className="max-w-48 truncate">{label}</span>
              </button>
              <PopoverTrigger asChild>
                <button type="button" className="media-action rounded-l-none" {...chevronProps}>
                  <ChevronDownIcon aria-hidden className="size-4" />
                </button>
              </PopoverTrigger>
            </>
          ) : (
            <>
              <Button type="button" size="sm" variant="outline" className="min-w-0 max-w-64 rounded-r-none border-r-0" title={title} aria-description={destination || undefined} disabled={disabled} onClick={add}>
                <SendIcon aria-hidden />
                <span className="truncate">{label}</span>
              </Button>
              <PopoverTrigger asChild>
                <Button type="button" size="icon-sm" variant="outline" className="rounded-l-none" {...chevronProps}>
                  <ChevronDownIcon aria-hidden />
                </Button>
              </PopoverTrigger>
            </>
          )}
        </div>
      }
    />
  )
}

/** The picker a menu's Choose session opens: `picker` renders it outside the menu, which closes
 * as it opens, and gives the focus back to the menu's trigger as it closes. */
export function useSessionPickerDialog(sendTo: SendTo, build?: Prepare): { choose: () => void; picker: ReactNode } {
  const [open, setOpen] = useState(false)
  const opener = useRef<HTMLElement | null>(null)
  return {
    choose: () => {
      opener.current = invoker()
      setOpen(true)
    },
    picker: <SessionPicker sendTo={sendTo} build={build} open={open} setOpen={setOpen} returnTo={() => opener.current} />,
  }
}

/** A picker the page shows, or, while `direct` and the source has a session to add to, an add
 * there without one. `returnTo` is where the focus goes once the picker closes. */
type PickerRequest = { id: number; source: Source; linked: readonly Linked[]; options: SendToOptions; build?: Prepare; onSent?: () => void; direct: boolean; returnTo: HTMLElement | null }

let requested: PickerRequest | null = null
let requests = 0
const watchers = new Set<() => void>()

function request(next: Omit<PickerRequest, "id" | "returnTo"> | null) {
  requested = next && { ...next, id: ++requests, returnTo: invoker() }
  for (const watcher of watchers) watcher()
}

function watch(watcher: () => void): () => void {
  watchers.add(watcher)
  return () => watchers.delete(watcher)
}

/** Opens the picker for `sendTo` in {@link SessionPickerHost}, so it outlives the menu that asked,
 * which closes as it opens. */
export function openSessionPicker(sendTo: SendTo, build?: Prepare, onSent?: () => void) {
  request({ source: sendTo.source, linked: sendTo.linked, options: sendTo.options, build, onSent, direct: false })
}

/** Opens the picker for what `source` adds, for a caller that ranks no sessions itself. */
export function pickSessionFor(source: Source, build: Prepare, options: SendToOptions = NO_OPTIONS) {
  request({ source, linked: NOT_LINKED, options, build, direct: false })
}

/** Adds what `build` makes to the session `sendTo` adds to, or opens the picker without one. */
export function sendOrPick(sendTo: SendTo, build: Prepare, onSent?: () => void) {
  if (sendTo.target) void sendTo.sendPrepared(build).then((sent) => sent && onSent?.())
  else openSessionPicker(sendTo, build, onSent)
}

/** {@link sendOrPick} for what `source` adds, for a caller that ranks no sessions itself, such as a
 * shortcut. */
export function sendOrPickFor(source: Source, build: Prepare, options: SendToOptions = NO_OPTIONS) {
  request({ source, linked: NOT_LINKED, options, build, direct: true })
}

function RequestedPicker({ asked }: { asked: PickerRequest }) {
  const sendTo = useSendTo(asked.source, asked.linked, asked.options)
  const [direct] = useState(asked.direct && asked.build !== undefined && sendTo.target !== null)
  useEffect(() => {
    if (!direct || !asked.build) return
    request(null)
    void sendTo.sendPrepared(asked.build).then((sent) => sent && asked.onSent?.())
  }, [direct])
  if (direct) return null
  return <SessionPicker sendTo={sendTo} build={asked.build} onSent={asked.onSent} open setOpen={(open) => open || request(null)} returnTo={() => asked.returnTo} />
}

/** Where the pickers that {@link openSessionPicker} opens show, once per page, which drops the
 * one asked for as it goes. */
export function SessionPickerHost() {
  const asked = useSyncExternalStore(watch, () => requested)
  useEffect(() => () => request(null), [])
  return asked && <RequestedPicker key={asked.id} asked={asked} />
}

/** A menu's "Add to session" submenu: the default session first, then the other suggested ones,
 * Choose session, and New session where the source has a project. With `build` an item adds at
 * once; without it, the items choose the session the source adds to next. Choose session opens
 * the page's picker unless `choose` opens one of its own. */
export function AddToSessionMenu({
  sendTo,
  build,
  onSent,
  choose,
  heading,
  kind = "dropdown",
}: {
  sendTo: SendTo
  build?: Prepare
  onSent?: () => void
  choose?: () => void
  heading?: string
  kind?: MenuKind
}) {
  const { Item, Portal, RadioGroup, Separator, Sub, SubContent, SubTrigger } = menuParts(kind)
  const { target, place } = sendTo
  const placeName = useApp((state) => place && placeInSpace(state.spaces, openingSpace(state, place.node, place.root), place.name))
  const shown = [...(target ? [target] : []), ...sendTo.candidates.filter((candidate) => candidate.group === "suggested" && candidate.id !== target?.id)].slice(0, MAX_MENU_SESSIONS)
  const add = (to: Candidate) => {
    if (build) void sendTo.sendPrepared(build, { to }).then((sent) => sent && onSent?.())
    else sendTo.choose(to)
  }
  const items = shown.map((candidate) => <SessionMenuItem key={candidate.id} kind={kind} candidate={candidate} radio={!build} onSelect={() => add(candidate)} />)
  return (
    <Sub>
      <SubTrigger aria-label={target ? `${ADD_TO_SESSION}, ${target.title}` : ADD_TO_SESSION}>
        <SendIcon />
        {ADD_TO_SESSION}
        {target && <span className="max-w-40 truncate text-muted-foreground">{target.title}</span>}
      </SubTrigger>
      <Portal>
        <SubContent className="max-w-80">
          {heading && <div className="px-2 py-1.5 text-xs font-medium text-muted-foreground">{heading}</div>}
          {build ? items : <RadioGroup value={target?.id ?? ""}>{items}</RadioGroup>}
          <Item onSelect={choose ?? (() => openSessionPicker(sendTo, build, onSent))}>{CHOOSE_SESSION}</Item>
          {place && (
            <>
              <Separator />
              <Item onSelect={() => void sendTo.newSession(place, build).then((sent) => sent && build && onSent?.())}>
                <PlusIcon />
                {newSessionLabel(placeName)}
              </Item>
            </>
          )}
        </SubContent>
      </Portal>
    </Sub>
  )
}

/** {@link AddToSessionMenu} for what `source` adds, the sessions `linked` names first, as `options` say. */
export function SessionMenuFor({ source, linked, options, build, kind }: { source: Source; linked?: readonly Linked[]; options?: SendToOptions; build: Prepare; kind?: MenuKind }) {
  return <AddToSessionMenu sendTo={useSendTo(source, linked, options)} build={build} kind={kind} />
}

function SessionMenuItem({ kind, candidate, radio, onSelect }: { kind: MenuKind; candidate: Candidate; radio: boolean; onSelect: () => void }) {
  const { Item, RadioItem } = menuParts(kind)
  const waiting = useWaiting(candidate.id)
  const content = (
    <>
      <span className="truncate">{candidate.title}</span>
      {waiting && <span className="ml-auto shrink-0 text-xs text-muted-foreground">{waiting}</span>}
    </>
  )
  const props = { "data-session-id": candidate.id, "aria-label": waiting ? `${candidate.title}, ${waiting}` : undefined, onSelect }
  return radio ? <RadioItem value={candidate.id} {...props}>{content}</RadioItem> : <Item {...props}>{content}</Item>
}
