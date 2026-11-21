import { brief } from "@/chat/budget"
import { isContainer, keysOf, type Container } from "@/chat/json-tree"

export const MORE_ROWS = "Show more rows"
export const FORMAT_FAILED = "This value is too deep to format."
const INDENT = 2
/** Levels a small value shows open before the reader opens more. */
export const OPEN_LEVELS = 2
/** Past this many nodes or characters a value starts with only its root row. */
export const LARGE_NODES = 100
export const LARGE_CHARS = 16 * 1024
/** Rows a tree draws before it offers more, however many branches are open. */
export const ROW_BUDGET = 250
export const SEARCH_MATCHES = 100
export const SEARCH_NODES = 2000
const SEARCH_CHARS = 4096
const SEARCH_DEPTH = 100
const IDENTIFIER = /^[a-zA-Z_$][\w$]*$/
const ROOT_PATH = "$"

type Key = number | string
export type Path = readonly Key[]
/** The child each container on the way to a search hit shows, by the container's id. */
export type Trail = ReadonlyMap<string, Key>

/** A line of the tree: a value, the line that closes an open container, or
 * the offer of the rest of a container's children. `id` is the JSON Pointer
 * of `path`, and `open` is set on nonempty containers only. */
export interface TreeRow {
  kind: "node" | "close" | "more"
  path: Path
  id: string
  value: unknown
  comma: boolean
  count: number
  open?: boolean
  position: number
  siblings: number
}

/** Which containers are open: those above `levels` deep, except the ids in
 * `exceptions`, which are the other way round. */
export interface Folds {
  levels: number
  exceptions: ReadonlySet<string>
}

/** What a tree shows: its folds, the pages each container has shown, the
 * size of a page, how many rows it draws, and, while a search hit lies past
 * those rows, the trail down to it. */
export interface View {
  fold: Folds
  pages: ReadonlyMap<string, number>
  pageSize: number
  budget: number
  trail?: Trail
}

export interface SearchResult {
  paths: Path[]
  partial: boolean
}

function childOf(value: Container, key: Key): unknown {
  return (value as Record<Key, unknown>)[key]
}

function sizeOf(value: Container): number {
  return Array.isArray(value) ? value.length : Object.keys(value).length
}

/** How many children a closed container holds, as in "3 keys" or "1 item". */
export function tally(row: TreeRow): string {
  const noun = Array.isArray(row.value) ? "item" : "key"
  return `${row.count} ${noun}${row.count === 1 ? "" : "s"}`
}

/** `value` as indented JSON text, or undefined where it is too deep to format. */
export function formatted(value: unknown): string | undefined {
  try {
    return JSON.stringify(value, null, INDENT)
  } catch {
    return undefined
  }
}

export function showWhole(characters: number): string {
  return `Show all · ${characters.toLocaleString()} characters`
}

/** A row's key as JSON writes it: an index in brackets, a name quoted and cut to a summary. */
export function keyLabel(key: Key): string {
  return typeof key === "number" ? `[${key}]` : JSON.stringify(brief(key))
}

/** How a container reads on its row: its opening bracket while open, else
 * both brackets, around an ellipsis where it holds anything. */
export function brackets(row: TreeRow): string {
  const [opening, closing] = Array.isArray(row.value) ? "[]" : "{}"
  if (row.open) return opening
  return row.count > 0 ? `${opening}…${closing}` : opening + closing
}

/** A scalar as JSON writes it, a string quoted and cut to a summary. */
export function leafText(value: unknown): string {
  return typeof value === "string" ? JSON.stringify(brief(value)) : String(value)
}

export function jsonPointer(path: Path): string {
  return path.map((key) => `/${String(key).replaceAll("~", "~0").replaceAll("/", "~1")}`).join("")
}

function pathStep(key: Key, index: number): string {
  if (typeof key === "number") return `[${key}]`
  if (!IDENTIFIER.test(key)) return `[${JSON.stringify(key)}]`
  return index === 0 ? key : `.${key}`
}

/** `path` as code reads it, as in `items[0].name`, and `$` for the root. */
export function displayPath(path: Path): string {
  return path.map(pathStep).join("") || ROOT_PATH
}

/** Whether `value` passes LARGE_NODES nodes or LARGE_CHARS characters,
 * found without walking a wide container or a long string in full. */
export function isLarge(value: unknown): boolean {
  let nodes = 0
  let chars = 0
  function exceeds(item: unknown): boolean {
    if (typeof item === "string") chars += item.length
    nodes++
    if (nodes > LARGE_NODES || chars > LARGE_CHARS) return true
    if (!isContainer(item)) return false
    for (const key of keysOf(item)) {
      if (typeof key === "string") chars += key.length
      if (exceeds(childOf(item, key))) return true
    }
    return false
  }
  return exceeds(value)
}

/** The paths of up to `cap` keys and scalars that hold `query`, ignoring
 * case. A search reads at most SEARCH_NODES nodes, SEARCH_DEPTH levels and
 * the first SEARCH_CHARS characters of each key and value, and says it is
 * partial where it stopped short of any of them. */
export function search(value: unknown, query: string, cap = SEARCH_MATCHES): SearchResult {
  const needle = query.trim().toLowerCase()
  const paths: Path[] = []
  let visited = 0
  let partial = false
  const holds = (text: string) => {
    if (text.length > SEARCH_CHARS) partial = true
    return text.slice(0, SEARCH_CHARS).toLowerCase().includes(needle)
  }
  function visit(item: unknown, path: Path): boolean {
    if (visited++ >= SEARCH_NODES || paths.length >= cap) return false
    const key = path.at(-1)
    const keyHolds = typeof key === "string" && holds(key)
    if (!isContainer(item)) {
      if (keyHolds || holds(String(item))) paths.push(path)
      return true
    }
    if (keyHolds) paths.push(path)
    if (path.length === SEARCH_DEPTH) {
      partial = true
      return true
    }
    for (const childKey of keysOf(item)) {
      if (!visit(childOf(item, childKey), [...path, childKey])) return false
    }
    return true
  }
  if (needle && !visit(value, [])) partial = true
  return { paths, partial }
}

export function folds(levels: number): Folds {
  return { levels, exceptions: new Set() }
}

/** `fold` with `row` opened or closed. Opening the root opens every level,
 * and closing it closes them all. */
export function toggle(fold: Folds, row: TreeRow): Folds {
  if (row.path.length === 0) return folds(row.open ? 0 : Infinity)
  const exceptions = new Set(fold.exceptions)
  if (!exceptions.delete(row.id)) exceptions.add(row.id)
  return { ...fold, exceptions }
}

/** The containers above a search hit at `path`, each with the key that
 * leads on toward it. */
export function ancestors(path: Path): Map<string, Key> {
  return new Map(path.map((key, index) => [jsonPointer(path.slice(0, index)), key]))
}

/** The rows `view` shows of `value`, at most its budget, and whether more
 * follow. It reads children of open containers only, and holds one cursor
 * per open level rather than lists of entries. */
export function visibleRows(value: unknown, view: View): { rows: TreeRow[]; more: boolean } {
  const { fold, pages, pageSize, budget, trail } = view
  function node(item: unknown, path: Path, position: number, siblings: number): TreeRow {
    const id = jsonPointer(path)
    const count = isContainer(item) ? sizeOf(item) : 0
    const shallow = path.length < fold.levels
    const open = count > 0 ? shallow !== fold.exceptions.has(id) : undefined
    return { kind: "node", id, path, value: item, count, open, position, siblings, comma: position < siblings }
  }
  function* children(row: TreeRow): Generator<TreeRow> {
    if (!isContainer(row.value)) return
    const only = trail?.get(row.id)
    const shown = (pages.get(row.id) ?? 1) * pageSize
    let position = 0
    for (const key of keysOf(row.value)) {
      position++
      if (only === undefined && position > shown) {
        yield { ...row, kind: "more", count: row.count - shown }
        break
      }
      if (only !== undefined && only !== key) continue
      yield node(childOf(row.value, key), [...row.path, key], position, row.count)
      if (only !== undefined) break
    }
    yield { ...row, kind: "close" }
  }
  const rows: TreeRow[] = []
  const stack: Iterator<TreeRow>[] = [[node(value, [], 1, 1)].values()]
  while (stack.length > 0) {
    const next = stack.at(-1)!.next()
    if (next.done) {
      stack.pop()
      continue
    }
    if (rows.length === budget) return { rows, more: true }
    rows.push(next.value)
    if (next.value.kind === "node" && next.value.open) stack.push(children(next.value))
  }
  return { rows, more: false }
}
