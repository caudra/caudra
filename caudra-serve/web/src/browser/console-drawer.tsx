import { useId, useLayoutEffect, useRef, useState } from "react"
import { ChevronDownIcon, ChevronUpIcon, TerminalIcon } from "lucide-react"
import { Badge } from "@/components/ui/badge"
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "@/components/ui/sheet"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { Control } from "./control"
import { levelCounts, shownLines, type ConsoleFilter, type ConsoleLine } from "./console"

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

type Props = {
  lines: ConsoleLine[]
  clear: () => void
  cite: (line: ConsoleLine) => void
  citeBlocked: string | null
}

export function ConsoleDrawer(props: Props) {
  const phone = usePhoneLayout()
  const [open, setOpen] = useState(false)
  const body = useId()
  const counts = levelCounts(props.lines)
  const problems = counts.error + counts.warning
  return (
    <section className="browser-console" aria-label="Console">
      <button
        className="browser-console-toggle"
        aria-expanded={open}
        aria-controls={open && !phone ? body : undefined}
        aria-label={`Console, ${plural(counts.error, "error")}, ${plural(counts.warning, "warning")}`}
        onClick={() => setOpen(!open)}
      >
        <TerminalIcon />
        Console
        {!!problems && (
          <Badge variant={counts.error ? "destructive" : "secondary"} data-testid="console-badge">
            {problems}
          </Badge>
        )}
        {open && !phone ? <ChevronDownIcon /> : <ChevronUpIcon />}
      </button>
      {phone ? (
        <Sheet open={open} onOpenChange={setOpen}>
          <SheetContent side="bottom" className="browser-console-sheet">
            <SheetTitle className="px-3 pt-3">Console</SheetTitle>
            <SheetDescription className="px-3">{SCOPE_NOTE}</SheetDescription>
            <ConsoleBody {...props} />
          </SheetContent>
        </Sheet>
      ) : (
        open && (
          <div id={body} className="browser-console-body">
            <ConsoleBody {...props} note />
          </div>
        )
      )}
    </section>
  )
}

function ConsoleBody({
  lines,
  clear,
  cite,
  citeBlocked,
  note = false
}: Props & { note?: boolean }) {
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
                aria-label={`Cite ${LEVEL_LABELS[line.level].toLowerCase()} in the composer`}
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
