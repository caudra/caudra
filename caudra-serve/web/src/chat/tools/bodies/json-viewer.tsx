import { ChevronDownIcon, ChevronRightIcon, CopyIcon, LinkIcon } from "lucide-react"
import { useEffect, useId, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from "react"
import { toast } from "sonner"

import { brief, SUMMARY_CHARS } from "@/chat/budget"
import { isContainer } from "@/chat/json-tree"
import {
  ancestors,
  displayPath,
  folds,
  isLarge,
  jsonPointer,
  OPEN_LEVELS,
  ROW_BUDGET,
  search,
  tally,
  toggle,
  visibleRows,
  type Folds,
  type Path,
  type Trail,
  type TreeRow,
} from "@/chat/json-tree-rows"
import { CodeBlock } from "#web/chat/code-block"
import { BoundedText } from "#web/chat/show-more"
import { Caption } from "#web/chat/tools/bodies/kit"
import { PAGE_ENTRIES } from "@/chat/tools/output"
import { Button } from "#web/components/ui/button"
import { copy } from "#web/lib/clipboard"
import "#web/chat/tools/bodies/json-viewer.css"

const INDENT_CH = 2
/** The JSON Pointer of the root, which holds the tab stop until the reader moves it. */
const ROOT_ID = ""
const TREE_ITEM = '[role="treeitem"]'
const CURRENT_HIT = '[aria-current="true"]'
export const COPY_VALUE = "Copy value"
export const COPY_PATH = "Copy path"
const FORMAT_FAILED = "This value is too deep to format."
export const FORMATTED = "Formatted JSON"
const SEARCH_LABEL = "Search JSON"
const NO_MATCHES = "No matches"
const PARTIAL_SEARCH = "Partial results"
export const MORE_ROWS = "Show more rows"

/** The folds a reader changed during a search, kept while it stays on the same hit. */
interface SearchFolds {
  trail: Trail
  fold: Folds
}

/** What a row asks of its tree. */
interface RowActions {
  select: (id: string) => void
  toggle: (row: TreeRow) => void
  keyDown: (event: KeyboardEvent<HTMLElement>, row: TreeRow) => void
}

function formatted(value: unknown): string | undefined {
  try {
    return JSON.stringify(value, null, INDENT_CH)
  } catch {
    return undefined
  }
}

/** Copies `source` where the value arrived as text, else the value formatted. */
function copyValue(value: unknown, source?: string) {
  const text = source ?? formatted(value)
  if (text === undefined) toast.error(FORMAT_FAILED)
  else copy(text, "Value")
}

function indent(path: Path): CSSProperties {
  return { paddingInlineStart: `${INDENT_CH * path.length}ch` }
}

export function showWhole(characters: number): string {
  return `Show all · ${characters.toLocaleString()} characters`
}

function keyLabel(key: number | string): string {
  return typeof key === "number" ? `[${key}]` : JSON.stringify(brief(key))
}

/** How a container reads on its row: its opening bracket while open, else
 * both brackets, around an ellipsis where it holds anything. */
function brackets(row: TreeRow): string {
  const [opening, closing] = Array.isArray(row.value) ? "[]" : "{}"
  if (row.open) return opening
  return row.count > 0 ? `${opening}…${closing}` : opening + closing
}

function searchStatus(hits: number, current: number, partial: boolean): string {
  const found = hits > 0 ? `${current + 1} of ${hits}` : NO_MATCHES
  return partial ? `${found} · ${PARTIAL_SEARCH}` : found
}

/** The folds in force: the reader's own while not searching, else the ones
 * that open the way to the hit, until the reader changes them. */
function foldsInForce(browse: Folds, trail: Trail | undefined, changed: SearchFolds | undefined): Folds {
  if (trail === undefined) return browse
  if (changed?.trail === trail) return changed.fold
  return { levels: 0, exceptions: new Set(trail.keys()) }
}

/** A scalar, a long string cut to a summary until the reader asks for all of it. */
function Leaf({ value }: { value: unknown }) {
  const [whole, setWhole] = useState(false)
  const long = typeof value === "string" && value.length > SUMMARY_CHARS
  if (long && whole) return <BoundedText text={JSON.stringify(value)} className="json-leaf-whole" />
  return (
    <>
      <span className="json-leaf" data-type={value === null ? "null" : typeof value}>
        {typeof value === "string" ? JSON.stringify(brief(value)) : String(value)}
      </span>
      {long && (
        <Button type="button" variant="link" size="xs" onClick={() => setWhole(true)}>
          {showWhole(value.length)}
        </Button>
      )}
    </>
  )
}

function Line({ row }: { row: TreeRow }) {
  const key = row.path.at(-1)
  const Chevron = row.open ? ChevronDownIcon : ChevronRightIcon
  return (
    <>
      <span className="json-mark" aria-hidden>
        {row.open !== undefined && <Chevron />}
      </span>
      {key !== undefined && (
        <>
          <span className="json-key">{keyLabel(key)}</span>
          {": "}
        </>
      )}
      {isContainer(row.value) ? brackets(row) : <Leaf value={row.value} />}
      {!row.open && row.comma && ","}
      {row.open === false && <span className="json-count"> {tally(row)}</span>}
    </>
  )
}

/** A value's row: a tree item that opens and closes on a click or a key,
 * with buttons that copy its value and its path. */
function NodeRow({ row, match, selected, actions }: { row: TreeRow; match: boolean; selected: boolean; actions: RowActions }) {
  const label = useId()
  const tabIndex = selected ? 0 : -1
  return (
    <div
      role="treeitem"
      aria-level={row.path.length + 1}
      aria-posinset={row.position}
      aria-setsize={row.siblings}
      aria-labelledby={label}
      aria-expanded={row.open}
      aria-current={match || undefined}
      tabIndex={tabIndex}
      className="json-row"
      data-path={row.id}
      style={indent(row.path)}
      onFocus={() => actions.select(row.id)}
      onKeyDown={(event) => {
        if (event.target === event.currentTarget) actions.keyDown(event, row)
      }}
      onClick={(event) => {
        if ((event.target as Element).closest("button")) return
        event.currentTarget.focus()
        if (row.open !== undefined) actions.toggle(row)
      }}
    >
      <span id={label}>
        <Line row={row} />
      </span>
      <span className="json-actions">
        <button type="button" title={COPY_VALUE} aria-label={COPY_VALUE} tabIndex={tabIndex} onClick={() => copyValue(row.value)}>
          <CopyIcon />
        </button>
        <button
          type="button"
          title={COPY_PATH}
          aria-label={COPY_PATH}
          tabIndex={tabIndex}
          onClick={() => copy(displayPath(row.path), "Path")}
        >
          <LinkIcon />
        </button>
      </span>
    </div>
  )
}

function CloseRow({ row }: { row: TreeRow }) {
  return (
    <div className="json-close" style={indent(row.path)} aria-hidden>
      {Array.isArray(row.value) ? "]" : "}"}
      {row.comma && ","}
    </div>
  )
}

/** The value as text: as it arrived where that is known, else formatted and labelled so. */
function Raw({ value, source }: { value: unknown; source?: string }) {
  const text = useMemo(() => source ?? formatted(value), [source, value])
  if (text === undefined) return <p role="alert">{FORMAT_FAILED}</p>
  return (
    <>
      {source === undefined && <Caption>{FORMATTED}</Caption>}
      <CodeBlock language="json" text={text} />
    </>
  )
}

/** A JSON value as punctuated rows that open and close, with a row budget
 * shared by all its open branches, a search that opens the way to each hit,
 * and its text on request. `source` is the text the value arrived as. */
export default function JsonViewer({ value, source }: { value: unknown; source?: string }) {
  const tree = useRef<HTMLDivElement>(null)
  const [raw, setRaw] = useState(false)
  const [browse, setBrowse] = useState(() => folds(isLarge(value) ? 0 : OPEN_LEVELS))
  const [searchFolds, setSearchFolds] = useState<SearchFolds>()
  const [pages, setPages] = useState<ReadonlyMap<string, number>>(() => new Map())
  const [pageSize, setPageSize] = useState(PAGE_ENTRIES)
  const [budget, setBudget] = useState(ROW_BUDGET)
  const [active, select] = useState(ROOT_ID)
  const [query, setQuery] = useState("")
  const [hitIndex, setHitIndex] = useState(0)
  const { paths, partial } = useMemo(() => search(value, query), [value, query])
  const current = paths.length > 0 ? hitIndex % paths.length : 0
  const hit = paths.at(current)
  const matchId = hit === undefined ? undefined : jsonPointer(hit)
  const trail = useMemo(() => (hit === undefined ? undefined : ancestors(hit)), [hit])
  const fold = useMemo(() => foldsInForce(browse, trail, searchFolds), [browse, trail, searchFolds])
  const { rows, more } = useMemo(() => {
    const view = { fold, pages, pageSize, budget }
    const shown = visibleRows(value, view)
    if (trail === undefined || shown.rows.some((row) => row.id === matchId)) return shown
    return visibleRows(value, { ...view, trail })
  }, [value, fold, pages, pageSize, budget, trail, matchId])
  const tabStop = rows.some((row) => row.id === active) ? active : ROOT_ID

  useEffect(() => {
    if (matchId === undefined) return
    select(matchId)
    tree.current?.querySelector(CURRENT_HIT)?.scrollIntoView({ block: "nearest" })
  }, [matchId])

  const stepHit = (delta: number) => {
    if (paths.length > 0) setHitIndex((current + delta + paths.length) % paths.length)
  }
  const changeFold = (row: TreeRow) => {
    const next = toggle(fold, row)
    if (trail === undefined) setBrowse(next)
    else setSearchFolds({ trail, fold: next })
  }
  const foldAll = (open: boolean) => {
    setQuery("")
    setBrowse(folds(open ? Infinity : 0))
    setPageSize(open ? Infinity : PAGE_ENTRIES)
    setPages(new Map())
    setBudget(ROW_BUDGET)
    select(ROOT_ID)
  }
  const showNextPage = (id: string) => setPages(new Map(pages).set(id, (pages.get(id) ?? 1) + 1))

  function keyDown(event: KeyboardEvent<HTMLElement>, row: TreeRow) {
    const items = [...tree.current!.querySelectorAll<HTMLElement>(TREE_ITEM)]
    const at = items.indexOf(event.currentTarget)
    const next = items.at(at + 1)
    switch (event.key) {
      case "ArrowUp":
        if (at > 0) items[at - 1].focus()
        break
      case "ArrowDown":
        next?.focus()
        break
      case "Home":
        items.at(0)?.focus()
        break
      case "End":
        items.at(-1)?.focus()
        break
      case "ArrowRight":
        if (row.open === false) changeFold(row)
        else if (row.open && next?.getAttribute("aria-level") === String(row.path.length + 2)) next.focus()
        break
      case "ArrowLeft":
        if (row.open) changeFold(row)
        else items.find((item) => item.dataset.path === jsonPointer(row.path.slice(0, -1)))?.focus()
        break
      case "Enter":
      case " ":
        if (row.open !== undefined) changeFold(row)
        break
      default:
        return
    }
    event.preventDefault()
    event.stopPropagation()
  }

  function searchKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === "Enter") {
      event.preventDefault()
      stepHit(event.shiftKey ? -1 : 1)
    } else if (event.key === "Escape" && query !== "") {
      event.preventDefault()
      event.stopPropagation()
      setQuery("")
    }
  }

  const actions: RowActions = { select, toggle: changeFold, keyDown }
  return (
    <div className="json-tree" data-testid="json-tree">
      <div className="json-toolbar" role="group" aria-label="JSON controls">
        {!raw && (
          <>
            <Button type="button" variant="ghost" size="xs" onClick={() => foldAll(true)}>
              Expand all
            </Button>
            <Button type="button" variant="ghost" size="xs" onClick={() => foldAll(false)}>
              Collapse all
            </Button>
            <Button type="button" variant="ghost" size="xs" onClick={() => copyValue(value, source)}>
              Copy
            </Button>
          </>
        )}
        <Button type="button" variant="ghost" size="xs" onClick={() => setRaw(!raw)}>
          {raw ? "Tree" : "Raw"}
        </Button>
        {!raw && (
          <input
            type="search"
            aria-label={SEARCH_LABEL}
            placeholder="Search"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value)
              setHitIndex(0)
            }}
            onKeyDown={searchKeyDown}
          />
        )}
        {!raw && query.trim() !== "" && (
          <>
            <span role="status">{searchStatus(paths.length, current, partial)}</span>
            <Button type="button" variant="ghost" size="xs" disabled={paths.length < 2} onClick={() => stepHit(-1)}>
              Previous
            </Button>
            <Button type="button" variant="ghost" size="xs" disabled={paths.length < 2} onClick={() => stepHit(1)}>
              Next
            </Button>
          </>
        )}
      </div>
      {raw ? (
        <Raw value={value} source={source} />
      ) : (
        <div role="tree" aria-label="JSON" ref={tree}>
          {rows.map((row) => {
            const key = row.kind + row.id
            switch (row.kind) {
              case "close":
                return <CloseRow key={key} row={row} />
              case "more":
                return (
                  <Button
                    key={key}
                    type="button"
                    variant="link"
                    size="xs"
                    style={indent(row.path)}
                    onClick={() => showNextPage(row.id)}
                  >
                    Show more · {row.count} remaining
                  </Button>
                )
              case "node":
                return (
                  <NodeRow key={key} row={row} match={row.id === matchId} selected={row.id === tabStop} actions={actions} />
                )
            }
          })}
          {more && (
            <Button type="button" variant="outline" size="sm" onClick={() => setBudget(budget + ROW_BUDGET)}>
              {MORE_ROWS}
            </Button>
          )}
        </div>
      )}
    </div>
  )
}
