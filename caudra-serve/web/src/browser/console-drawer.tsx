import { useLayoutEffect, useRef, useState } from "react"
import { TerminalIcon } from "lucide-react"
import { Badge } from "#web/components/ui/badge"
import { DropdownMenuItem } from "#web/components/ui/dropdown-menu"
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "#web/components/ui/sheet"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useDragToDismiss } from "#web/lib/drag-dismiss"
import { Control } from "./control"
import { levelCounts, shownLines, type ConsoleFilter, type ConsoleLine } from "./console"
import { useConsoleLines, type PageFeed } from "./use-browser"

const STICK_PX = 24
const SCOPE_NOTE = "Shows messages logged while this tab is open in the panel."
const FILTERS: [ConsoleFilter, string][] = [
  ["all", "All"],
  ["error", "Errors"],
  ["warning", "Warnings"],
  ["info", "Info"]
]
const LEVEL_LABELS: Record<ConsoleLine["level"], string> = {
  error: "Error",
  warning: "Warning",
  info: "Info"
}

const plural = (count: number, noun: string) => `${count} ${noun}${count === 1 ? "" : "s"}`

/** The console of tab `tab`, which each part reads itself so a message draws only what shows it. */
type Source = {
  feed: PageFeed
  tab: string
}

type Props = Source & {
  clear: () => void
  cite: (line: ConsoleLine) => void
  citeBlocked: string | null
  /** The session a line cites into, by its title. */
  citeTo: string | null
}

type Toggle = {
  /** The id of the drawer the button opens below the page. */
  id: string
  open: boolean
  setOpen: (open: boolean) => void
}

/** The toolbar button that opens the console, counting its errors and warnings. */
export function ConsoleButton({ feed, tab, id, open, setOpen, inMenu = false }: Source & Toggle & { inMenu?: boolean }) {
  const phone = usePhoneLayout()
  const counts = levelCounts(useConsoleLines(feed, tab))
  const problems = counts.error + counts.warning
  const props = {
    "aria-expanded": open,
    "aria-controls": open && !phone ? id : undefined,
    "aria-label": `Console, ${plural(counts.error, "error")}, ${plural(counts.warning, "warning")}`
  }
  const content = (
    <>
      <TerminalIcon />
      {inMenu && "Console"}
      {!!problems && (
        <Badge variant={counts.error ? "destructive" : "secondary"} data-testid="console-badge">
          {problems}
        </Badge>
      )}
    </>
  )
  return inMenu ? (
    <DropdownMenuItem {...props} onSelect={() => setOpen(!open)}>{content}</DropdownMenuItem>
  ) : (
    <button {...props} className="browser-button" title="Console" onClick={() => setOpen(!open)}>{content}</button>
  )
}

/** The console's messages on a phone, as a bottom sheet. */
export function ConsoleSheet({ open, setOpen, ...props }: Props & Omit<Toggle, "id">) {
  const { target: dragTarget, surface: dragSurface } = useDragToDismiss<HTMLDivElement>({ axis: "y", direction: 1, onDismiss: () => setOpen(false) })
  return (
    <Sheet open={open} onOpenChange={setOpen}>
      <SheetContent ref={dragTarget} side="bottom" className="browser-console-sheet">
        <div {...dragSurface} className="browser-console-grab" data-testid="console-sheet-header">
          <span className="browser-console-handle" aria-hidden />
          <SheetTitle className="px-3">Console</SheetTitle>
          <SheetDescription className="px-3">{SCOPE_NOTE}</SheetDescription>
        </div>
        <ConsoleBody {...props} />
      </SheetContent>
    </Sheet>
  )
}

/** The console's messages below the page. */
export function ConsolePanel({ id, ...props }: Props & Pick<Toggle, "id">) {
  return (
    <section id={id} className="browser-console" aria-label="Console">
      <ConsoleBody {...props} note />
    </section>
  )
}

function ConsoleBody({
  feed,
  tab,
  clear,
  cite,
  citeBlocked,
  citeTo,
  note = false
}: Props & { note?: boolean }) {
  const lines = useConsoleLines(feed, tab)
  const [filter, setFilter] = useState<ConsoleFilter>("all")
  const list = useRef<HTMLOListElement>(null)
  const stuck = useRef(true)
  const shown = shownLines(lines, filter)
  useLayoutEffect(() => {
    const element = list.current
    if (element && stuck.current) element.scrollTop = element.scrollHeight
  }, [shown])
  return (
    <>
      <div className="browser-console-tools">
        <div role="group" aria-label="Console level">
          {FILTERS.map(([value, label]) => (
            <button
              key={value}
              className="browser-button"
              aria-pressed={filter === value}
              onClick={() => setFilter(value)}
            >
              {label}
            </button>
          ))}
        </div>
        <Control unavailable={lines.length ? null : "The console is empty."} onClick={clear}>
          Clear
        </Control>
      </div>
      {note && <p className="browser-console-note">{SCOPE_NOTE}</p>}
      {shown.length ? (
        <ol
          ref={list}
          className="browser-console-list"
          aria-label="Console messages"
          onScroll={(event) => {
            const element = event.currentTarget
            stuck.current =
              element.scrollHeight - element.scrollTop - element.clientHeight < STICK_PX
          }}
        >
          {shown.map((line) => (
            <li key={line.id} data-level={line.level}>
              <span className="browser-console-level">{LEVEL_LABELS[line.level]}</span>
              <span className="browser-console-text">
                {line.text}
                {line.url && <span className="browser-console-url">{line.url}</span>}
              </span>
              <Control
                unavailable={citeBlocked}
                aria-label={`Cite ${LEVEL_LABELS[line.level].toLowerCase()}${citeTo === null ? "" : ` in ${citeTo}`}`}
                onClick={() => cite(line)}
              >
                Cite
              </Control>
            </li>
          ))}
        </ol>
      ) : (
        <p className="browser-console-note">
          {lines.length ? "No messages at this level." : "No console messages yet."}
        </p>
      )}
    </>
  )
}
