import { useEffect, useId, useRef, useState, type ComponentProps, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import { CheckIcon, ChevronDownIcon, MinusIcon, SearchIcon } from "lucide-react"

import { Sticky, StickyScope } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { composing } from "#web/composer/paste-field"
import { moveKeyboardTo, useAutoFocus } from "#web/lib/soft-keyboard"
import { LIST_FAILED, READING_LIST, TYPE_INSTEAD } from "@/spaces/text"

const ADD = "Add"
const NO_MATCH = "Nothing in the list matches."
const ONE_ENTRY = "Paste one entry at a time."
const ALL_OF_IT = "All, also what is added later"
const ICON = "pointer-events-none absolute top-1/2 size-4 -translate-y-1/2 text-muted-foreground"

/** Something a field takes: what people call it, and the ID it is saved as. */
export interface Entry {
  id: string
  name?: string
  /** Says more below the name, in place of the ID. */
  detail?: string
  note?: string
  /** The heading it belongs under, which finds it also where it is listed under another one. */
  group?: string
  /** It can be neither taken nor given up, and the note says why. */
  off?: boolean
}
export interface EntryList {
  title: string
  entries: Entry[]
  /** All that belongs under the title, also what is listed further up. */
  members?: Entry[]
  /** The one ID for all of it, also for what is added later. */
  whole?: string
}
export type Lists = EntryList[]
/** One way to go on from the text of a field. A text goes into the field, and nothing is saved by it. */
export interface Fix {
  label: string
  take: string | (() => void)
}
/** What a field says of the text in it. */
export interface Said {
  text: string
  wrong?: boolean
  fixes?: Fix[]
  /** The text finds entries and is none itself, so Enter goes to the first of them. */
  finds?: boolean
}

/** What of `lists` has every word of `text`. A title stays without an entry while one ID stands for all it has. */
export function matching(lists: Lists, text: string) {
  const words = text.toLowerCase().split(/\s+/).filter(Boolean)
  return lists.flatMap(({ title, entries, members = entries, whole }) => {
    const found = ({ group, name, id, detail }: Entry) => words.every((word) => [title, group, name, id, detail].some((part) => part?.toLowerCase().includes(word)))
    const shown = { title, entries: entries.filter(found), members: members.filter(found), whole: members.every(found) ? whole : undefined }
    return shown.entries.length > 0 || shown.whole !== undefined ? [shown] : []
  })
}

/** What `fix` does in a field that `change` fills. */
const apply = ({ take }: Fix, change: (text: string) => void) => { if (typeof take === "string") change(take); else take() }

/** What a field says of its text, in a line or two that are always there, so nothing below them moves. The ways to go on
 * stand beside it. `focus` takes the keyboard back to the field, as the pressed button goes away. */
export function FieldSaid({ id, said: { text, wrong = false, fixes = [] }, change, focus, testId }: { id: string; said: Said; change: (text: string) => void; focus: () => void; testId: string }) {
  return (
    <div className="flex min-h-8 items-start gap-2 pointer-coarse:min-h-12 pointer-coarse:items-center">
      <p id={id} aria-live="polite" className={cn("min-w-0 flex-1 text-xs wrap-anywhere", wrong ? "text-destructive" : "text-muted-foreground")} data-testid={`${testId}-said`} data-wrong={wrong || undefined}>{text}</p>
      {fixes.length > 0 && (
        <span className="flex max-w-2/3 shrink-0 flex-wrap justify-end gap-1.5">
          {fixes.map((fix) => (
            <Button key={fix.label} type="button" size="xs" variant="outline" className="h-auto min-h-6 max-w-full whitespace-normal wrap-anywhere pointer-coarse:min-h-11" onClick={() => { apply(fix, change); focus() }} data-testid={`${testId}-fix`}>{fix.label}</Button>
          ))}
        </span>
      )}
    </div>
  )
}

/** Whether something is ticked, or only a part of it. */
type Ticked = boolean | "some"

function Box({ on }: { on: Ticked }) {
  return (
    <span aria-hidden className={cn("flex size-4 shrink-0 items-center justify-center rounded-[4px] border border-input", on && "border-primary bg-primary text-primary-foreground")}>
      {on === "some" ? <MinusIcon className="size-3.5" /> : on && <CheckIcon className="size-3.5" />}
    </span>
  )
}

/** A row of the list. A press on it leaves the keyboard in the field. */
function Row({ active, press, className, ...props }: ComponentProps<"div"> & { active: boolean; press?: () => void }) {
  return (
    <div
      role="option"
      className={cn("flex min-h-7.5 cursor-pointer items-center gap-2 rounded-md px-2 py-1 not-aria-disabled:hover:bg-accent aria-disabled:cursor-default aria-disabled:opacity-60 data-active:bg-accent pointer-coarse:min-h-11", className)}
      onPointerDown={(event) => event.preventDefault()}
      onClick={press}
      data-active={active || undefined}
      {...props}
    />
  )
}

/**
 * The one field for a limit and for each part of an agent. It takes a text of its own or a pick from its list, which has
 * what was used here first and picks nothing by itself. The arrow keys walk the list. Enter picks, adds, or takes the
 * correction when there is just one. With `pickAll` the field searches: its text stays while entries are ticked, and each
 * title has a box for all the search shows under it.
 */
export function EntryField({ label, value, onChange, lists, status, ticked, pick, pickAll, said, own, link, placeholder, over = false, none, before, children, focus = false, testId }: {
  label: string
  value: string
  onChange: (text: string) => void
  lists: Lists
  status?: "reading" | "failed"
  /** The IDs with a tick, for a field that takes several. */
  ticked?: string[]
  pick: (entry: Entry) => void
  /** Ticks or clears all of `ids`. */
  pickAll?: (ids: string[], on: boolean) => void
  said: Said
  /** Adds the text, or null while it cannot be added. A field that only holds one text leaves it out. */
  own?: (() => void) | null
  /** Takes the part of a pasted text that belongs in the field, or null to paste it as it is. */
  link?: (pasted: string) => string | null
  placeholder?: string
  /** Opens the list over what follows it, for a form with more fields. Else the list stays open. */
  over?: boolean
  /** What the list says while it has nothing. */
  none?: string
  /** Stands before the field, such as a choice of the tool. */
  before?: ReactNode
  /** Stands between the field and its list. */
  children?: ReactNode
  /** Whether its dialog opens on it. */
  focus?: boolean
  testId: string
}) {
  const id = useId()
  const input = useRef<HTMLInputElement>(null)
  const inputRef = useAutoFocus(input, focus)
  const list = useRef<HTMLDivElement>(null)
  const [typing, setTyping] = useState(false)
  const [opened, setOpened] = useState(false)
  /** The ID of the row that the arrow keys are on. */
  const [active, setActive] = useState<string | null>(null)
  const [multiple, setMultiple] = useState(false)
  /** How high the list is without a search, which keeps that room. */
  const [rest, setRest] = useState<number>()
  const search = pickAll !== undefined
  const sought = search || typing ? value.trim() : ""
  const shown = matching(lists, sought).map(({ title, entries, members, whole }, index) => {
    const ids = members.filter(({ off }) => !off).map(({ id }) => id)
    const count = members.filter(({ id }) => ticked?.includes(id)).length
    const most = members.filter(({ id, off }) => !off || ticked?.includes(id)).length
    const all = whole !== undefined && ticked?.includes(whole)
    const on: Ticked = all || (count > 0 && (count === most || "some"))
    return {
      title,
      entries,
      id: `${id}/${index}`,
      on,
      off: whole === undefined && ids.length === 0,
      note: all ? ALL_OF_IT : count > 0 && `${count} of ${most}`,
      toggle: () => pickAll?.(whole === undefined ? ids : on === true ? [whole, ...ids] : [whole], on !== true),
    }
  })
  /** A list over the form has to go once nothing in it matches, as it hides what the field says of the text. */
  const open = !over || (opened && !multiple && (shown.length > 0 || sought === ""))
  const optionId = (entry: Entry) => `${id}-${encodeURIComponent(entry.id)}`

  useEffect(() => {
    if (over && open) list.current?.scrollIntoView({ block: "nearest" })
  }, [over, open])
  useEffect(() => {
    if (active !== null) list.current?.querySelector("[data-active]")?.scrollIntoView({ block: "nearest" })
  }, [active])

  const refocus = () => void moveKeyboardTo(input.current)
  /** Lets the arrow keys go on from the row `id` after a press, but for a finger, which brings up no keyboard. */
  const goOnFrom = (id: string | null) => setActive(moveKeyboardTo(input.current, { preventScroll: true }) ? id : null)
  const write = (text: string) => {
    if (sought === "") setRest(list.current?.offsetHeight)
    list.current?.scrollTo(0, 0)
    setActive(null)
    setMultiple(false)
    onChange(text)
  }
  const change = (text: string) => {
    write(text)
    setTyping(false)
    setOpened(text === "")
  }
  const take = (entry: Entry) => {
    if (entry.off) return
    pick(entry)
    setMultiple(false)
    setTyping(false)
    setOpened(false)
    goOnFrom(over || !ticked ? null : optionId(entry))
  }
  const add = () => {
    own?.()
    setTyping(false)
    setActive(null)
    refocus()
  }
  const rows = shown.flatMap(({ title, entries, id, off, toggle }) => [
    ...(search && title && !off ? [{ id, press: toggle, heads: true }] : []),
    ...entries.filter(({ off }) => !off).map((entry) => ({ id: optionId(entry), press: () => take(entry), heads: false })),
  ])
  const current = open ? rows.find(({ id }) => id === active) : undefined
  const step = (by: 1 | -1) => {
    setOpened(true)
    const from = rows.findIndex(({ id }) => id === active)
    const at = from >= 0 ? from + by : by < 0 ? rows.length - 1 : Math.max(rows.findIndex(({ heads }) => !heads), 0)
    setActive(rows[Math.min(at, rows.length - 1)]?.id ?? null)
  }
  const press = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || composing(event.nativeEvent, event.currentTarget)) return
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      step(event.key === "ArrowDown" ? 1 : -1)
    } else if (event.key === "Enter") {
      if (!open && own === undefined && !said.fixes?.length && !multiple) return
      event.preventDefault()
      if (current) current.press()
      else if (multiple) setMultiple(false)
      else if (said.finds) step(1)
      else if (own) add()
      else if (said.fixes?.length === 1) apply(said.fixes[0]!, change)
      else setOpened(false)
    } else if (event.key === "Escape" && over && open) {
      event.preventDefault()
      event.stopPropagation()
      setOpened(false)
      setActive(null)
    }
  }

  // The fixed height ends within a row, which shows that more of them follow.
  const options = open && (
    <div
      ref={list}
      id={`${id}-list`}
      role="listbox"
      aria-label={label}
      aria-multiselectable={ticked !== undefined}
      className={cn(
        "overflow-y-auto overscroll-contain p-1 [--sticky-inset:-0.25rem] [--sticky-surface:var(--popover)]",
        over ? "absolute inset-x-0 top-full z-50 mt-1 max-h-68 rounded-md border bg-popover shadow-md"
          : search ? "max-h-[clamp(10.25rem,90dvh-30rem,30rem)] min-h-41 rounded-lg border tight:max-h-[max(10.25rem,100dvh-36rem)] tight:overscroll-auto"
          : "h-41 rounded-lg border pointer-coarse:h-45.5",
        !over && children && "mt-1.5",
      )}
      style={search && sought !== "" ? { height: rest } : undefined}
      data-testid={`${testId}-list`}
    >
      <StickyScope>
        {shown.map(({ title, entries, id: heading, on, off, note, toggle }) => (
          <div key={heading} role="group" aria-label={title || undefined} className="not-first:mt-1">
            {title && (
              <Sticky className="-mx-1 px-1">
                {search ? (
                  <Row id={heading} aria-selected={on === true} aria-disabled={off || undefined} active={current?.id === heading} press={off ? undefined : () => { toggle(); goOnFrom(heading) }} className="text-xs text-muted-foreground" data-testid={`${testId}-group`}>
                    <Box on={on} />
                    <span className="min-w-0 flex-1 font-semibold tracking-wide wrap-anywhere uppercase">{title}</span>
                    {note && <span className="max-w-2/3 shrink-0 wrap-anywhere">{note}</span>}
                  </Row>
                ) : <p aria-hidden className="px-2 pt-1 pb-0.5 text-xs font-medium text-muted-foreground">{title}</p>}
              </Sticky>
            )}
            {entries.map((entry) => {
              const { id: key, name, detail, note, off = false } = entry
              const second = detail ?? (name === undefined || name === key ? null : key)
              return (
                <Row key={key} id={optionId(entry)} aria-selected={ticked ? ticked.includes(key) : key === value} aria-disabled={off || undefined} active={current?.id === optionId(entry)} press={() => take(entry)} data-testid={`${testId}-option`} data-id={key}>
                  {ticked && <Box on={ticked.includes(key)} />}
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className={cn("wrap-anywhere", name === undefined && "font-mono text-xs")}>{name ?? key}</span>
                    {second && <span className={cn("wrap-anywhere text-xs text-muted-foreground", detail === undefined && "font-mono")}>{second}</span>}
                  </span>
                  {note && <span className="max-w-1/2 shrink-0 text-xs wrap-anywhere text-muted-foreground">{note}</span>}
                </Row>
              )
            })}
          </div>
        ))}
      </StickyScope>
      {(status || shown.length === 0) && <p role="status" className="px-2 py-1.5 text-xs text-muted-foreground">{status === "failed" ? `${LIST_FAILED} ${TYPE_INSTEAD}` : status === "reading" ? READING_LIST : sought === "" && none ? none : NO_MATCH}</p>}
    </div>
  )

  return (
    <div className={cn("flex min-w-0 flex-col gap-1 text-sm", search && "min-h-0")} data-testid={`${testId}-field`}>
      {!search && <label htmlFor={id} className="self-start font-medium">{label}</label>}
      <div className="relative">
        <div className="flex flex-wrap gap-2">
          {before}
          <div className="relative min-w-40 flex-1">
            {search && <SearchIcon aria-hidden className={cn(ICON, "left-2.5")} />}
            <Input
              ref={inputRef}
              id={id}
              type={search ? "search" : undefined}
              role="combobox"
              aria-label={search ? label : undefined}
              aria-expanded={open}
              aria-controls={open ? `${id}-list` : undefined}
              aria-activedescendant={current?.id}
              aria-autocomplete="list"
              aria-describedby={`${id}-said`}
              aria-invalid={multiple || (said.wrong && !(over && open))}
              value={value}
              placeholder={search ? label : placeholder}
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              enterKeyHint={own === undefined ? undefined : "done"}
              onChange={(event) => { write(event.target.value); setTyping(true); setOpened(true) }}
              onPaste={(event) => {
                const pasted = event.clipboardData.getData("text/plain").trim()
                if (/[\r\n]/.test(pasted)) {
                  event.preventDefault()
                  setMultiple(true)
                  setActive(null)
                  return
                }
                const taken = link?.(pasted)
                if (taken != null) {
                  event.preventDefault()
                  change(taken)
                }
              }}
              onClick={() => setOpened(true)}
              onBlur={() => { setOpened(false); setTyping(false); setActive(null); setMultiple(false) }}
              onKeyDown={press}
              className={cn("pointer-coarse:min-h-11", search ? "pl-8" : value !== "" && "font-mono", over && "pr-8")}
              data-testid={testId}
            />
            {over && <ChevronDownIcon aria-hidden className={cn(ICON, "right-2.5")} />}
          </div>
          {own !== undefined && <Button type="button" variant="outline" className="pointer-coarse:min-h-11" disabled={own === null} onClick={add} data-testid={`${testId}-add`}>{ADD}</Button>}
        </div>
        {over && options}
      </div>
      <FieldSaid id={`${id}-said`} said={multiple ? { text: ONE_ENTRY, wrong: true } : said} change={change} focus={refocus} testId={testId} />
      {children}
      {!over && options}
    </div>
  )
}
