import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import { CheckIcon, ChevronDownIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { composing } from "#web/composer/paste-field"
import { moveKeyboardTo, useAutoFocus } from "#web/lib/soft-keyboard"
import { LIST_FAILED, READING_LIST, TYPE_INSTEAD } from "@/spaces/text"

const ADD = "Add"
const NO_MATCH = "Nothing in the list matches."
const ONE_ENTRY = "Paste one entry at a time."

/** Something a field takes: what people call it, and the ID it is saved as. */
export interface Entry {
  id: string
  name?: string
  /** Says more below the name, in place of the ID. */
  detail?: string
  note?: string
  /** It cannot be taken, and the note says why. */
  off?: boolean
}
export interface EntryList {
  title: string
  entries: Entry[]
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
}

const holds = (sought: string) => ({ id, name, detail }: Entry) => [id, name, detail].some((text) => text?.toLowerCase().includes(sought))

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

/**
 * The one field for a limit and for each part of an agent. It takes a text of its own or a pick from its list, which has
 * what was used here first and picks nothing by itself. The arrow keys walk the list. Enter picks, adds, or takes the
 * correction when there is just one.
 */
export function EntryField({ label, value, onChange, lists, status, ticked, pick, said, own, link, placeholder, over = false, none, before, children, mono = true, focus = false, testId }: {
  label: string
  value: string
  onChange: (text: string) => void
  lists: Lists
  status?: "reading" | "failed"
  /** The IDs with a tick, for a field that takes several. */
  ticked?: string[]
  pick: (entry: Entry) => void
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
  mono?: boolean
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
  const [active, setActive] = useState<string | null>(null)
  const [multiple, setMultiple] = useState(false)
  const sought = typing ? value.trim().toLowerCase() : ""
  const shown = lists.map(({ title, entries }) => ({ title, entries: entries.filter(holds(sought)) })).filter(({ entries }) => entries.length > 0)
  /** A list over the form has to go once nothing in it matches, as it hides what the field says of the text. */
  const open = !over || (opened && !multiple && (shown.length > 0 || sought === ""))
  const free = shown.flatMap(({ entries }) => entries).filter(({ off }) => !off)
  const current = open ? free.find((entry) => entry.id === active) : undefined
  const optionId = (entry: Entry) => `${id}-${encodeURIComponent(entry.id)}`

  useEffect(() => {
    if (over && open) list.current?.scrollIntoView({ block: "nearest" })
  }, [over, open])
  useEffect(() => {
    if (active !== null) list.current?.querySelector("[data-active]")?.scrollIntoView({ block: "nearest" })
  }, [active])

  const refocus = () => void moveKeyboardTo(input.current)
  const change = (text: string) => {
    setActive(null)
    setMultiple(false)
    setTyping(false)
    setOpened(text === "")
    onChange(text)
  }
  const take = (entry: Entry) => {
    if (entry.off) return
    pick(entry)
    setMultiple(false)
    setTyping(false)
    setOpened(false)
    if (over || !ticked) setActive(null)
  }
  const add = () => {
    own?.()
    setTyping(false)
    setActive(null)
    refocus()
  }
  const step = (by: 1 | -1) => {
    setOpened(true)
    const at = active === null && by < 0 ? free.length - 1 : free.findIndex((entry) => entry.id === active) + by
    setActive(free[Math.min(at, free.length - 1)]?.id ?? null)
  }
  const press = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || composing(event.nativeEvent, event.currentTarget)) return
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      step(event.key === "ArrowDown" ? 1 : -1)
    } else if (event.key === "Enter") {
      if (!open && own === undefined && !said.fixes?.length && !multiple) return
      event.preventDefault()
      if (current) take(current)
      else if (multiple) setMultiple(false)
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

  // The height ends within a row, which shows that more of them follow.
  const options = open && (
    <div
      ref={list}
      id={`${id}-list`}
      role="listbox"
      aria-label={label}
      aria-multiselectable={ticked !== undefined}
      className={cn("overflow-y-auto overscroll-contain p-1", over ? "absolute inset-x-0 top-full z-50 mt-1 max-h-68 rounded-md border bg-popover shadow-md" : "h-41 rounded-lg border pointer-coarse:h-45.5", !over && children && "mt-1.5")}
      data-testid={`${testId}-list`}
    >
      {shown.map(({ title, entries }, index) => (
        <div key={`${index}-${title}`} role="group" aria-label={title || undefined} className="not-first:mt-1">
          {title && <p aria-hidden className="px-2 pt-1 pb-0.5 text-xs font-medium text-muted-foreground">{title}</p>}
          {entries.map((entry) => {
            const { id: key, name, detail, note, off = false } = entry
            const second = detail ?? (name === undefined || name === key ? null : key)
            return (
              <div
                key={key}
                id={optionId(entry)}
                role="option"
                aria-selected={ticked ? ticked.includes(key) : key === value}
                aria-disabled={off || undefined}
                className="flex min-h-7.5 cursor-pointer items-center gap-2 rounded-md px-2 py-1 not-aria-disabled:hover:bg-accent aria-disabled:cursor-default aria-disabled:opacity-60 data-active:bg-accent pointer-coarse:min-h-11"
                onPointerDown={(event) => event.preventDefault()}
                onClick={() => take(entry)}
                data-active={current === entry || undefined}
                data-testid={`${testId}-option`}
                data-id={key}
              >
                {ticked && (
                  <span aria-hidden className={cn("flex size-4 shrink-0 items-center justify-center rounded-[4px] border border-input", ticked.includes(key) && "border-primary bg-primary text-primary-foreground")}>
                    {ticked.includes(key) && <CheckIcon className="size-3.5" />}
                  </span>
                )}
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className={cn("wrap-anywhere", name === undefined && "font-mono text-xs")}>{name ?? key}</span>
                  {second && <span className={cn("wrap-anywhere text-xs text-muted-foreground", detail === undefined && "font-mono")}>{second}</span>}
                </span>
                {note && <span className="max-w-1/2 shrink-0 text-xs wrap-anywhere text-muted-foreground">{note}</span>}
              </div>
            )
          })}
        </div>
      ))}
      {(status || shown.length === 0) && <p role="status" className="px-2 py-1.5 text-xs text-muted-foreground">{status === "failed" ? `${LIST_FAILED} ${TYPE_INSTEAD}` : status === "reading" ? READING_LIST : sought === "" && none ? none : NO_MATCH}</p>}
    </div>
  )

  return (
    <div className="flex min-w-0 flex-col gap-1 text-sm" data-testid={`${testId}-field`}>
      <label htmlFor={id} className="self-start font-medium">{label}</label>
      <div className="relative">
        <div className="flex flex-wrap gap-2">
          {before}
          <div className="relative min-w-40 flex-1">
            <Input
              ref={inputRef}
              id={id}
              role="combobox"
              aria-expanded={open}
              aria-controls={open ? `${id}-list` : undefined}
              aria-activedescendant={current && optionId(current)}
              aria-autocomplete="list"
              aria-describedby={`${id}-said`}
              aria-invalid={multiple || (said.wrong && !(over && open))}
              value={value}
              placeholder={placeholder}
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              enterKeyHint={own === undefined ? undefined : "done"}
              onChange={(event) => { setMultiple(false); setTyping(true); setActive(null); setOpened(true); onChange(event.target.value) }}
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
              className={cn("pointer-coarse:min-h-11", mono && value !== "" && "font-mono", over && "pr-8")}
              data-testid={testId}
            />
            {over && <ChevronDownIcon aria-hidden className="pointer-events-none absolute top-1/2 right-2.5 size-4 -translate-y-1/2 text-muted-foreground" />}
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
