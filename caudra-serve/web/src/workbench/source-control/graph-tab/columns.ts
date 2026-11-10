import { z } from "zod"

export const COLUMNS_KEY = "caudra-graph-columns"
export const COLUMN_IDS = ["graph", "message", "author", "date", "commit"] as const
export type ColumnId = (typeof COLUMN_IDS)[number]
export const COLUMN_LABELS: Record<ColumnId, string> = { graph: "Graph", message: "Message", author: "Author", date: "Date", commit: "Commit" }
export const MIN_WIDTH = 32
const MIN_FLEX_WIDTH = 120
const MESSAGE_ROOM = 240
const DEFAULT_WIDTHS: Record<Exclude<ColumnId, "graph">, number> = { message: 360, author: 120, date: 110, commit: 72 }

/** The widths a user dragged columns to and the columns they hid, kept in this browser. */
export type ColumnSettings = { widths: Partial<Record<ColumnId, number>>; hidden: ColumnId[] }
export const DEFAULT_COLUMNS: ColumnSettings = { widths: {}, hidden: [] }

const columnId = z.enum(COLUMN_IDS)
const settingsSchema = z.object({
  widths: z.partialRecord(columnId, z.number().min(MIN_WIDTH)),
  hidden: z.array(columnId),
})

export function readColumns(storage: Pick<Storage, "getItem">): ColumnSettings {
  try {
    const parsed = settingsSchema.safeParse(JSON.parse(storage.getItem(COLUMNS_KEY) ?? "null"))
    if (!parsed.success || visibleColumns(parsed.data).length === 0) return DEFAULT_COLUMNS
    return parsed.data
  } catch {
    return DEFAULT_COLUMNS
  }
}

export function writeColumns(storage: Pick<Storage, "setItem">, settings: ColumnSettings) {
  try {
    storage.setItem(COLUMNS_KEY, JSON.stringify(settings))
  } catch {
    // Private browsing and full storage keep the columns for this page only.
  }
}

export function visibleColumns(settings: ColumnSettings): ColumnId[] {
  return COLUMN_IDS.filter(id => !settings.hidden.includes(id))
}

/** Shows `id`, or hides it unless it is the last column shown. */
export function toggleColumn(settings: ColumnSettings, id: ColumnId): ColumnSettings {
  if (settings.hidden.includes(id)) return { ...settings, hidden: settings.hidden.filter(other => other !== id) }
  if (visibleColumns(settings).length <= 1) return settings
  return { ...settings, hidden: [...settings.hidden, id] }
}

export function resizeColumn(settings: ColumnSettings, id: ColumnId, width: number): ColumnSettings {
  return { ...settings, widths: { ...settings.widths, [id]: Math.max(MIN_WIDTH, Math.round(width)) } }
}

/** The column that takes the room the others leave: the message, or the last one shown without it. */
export function flexColumn(visible: readonly ColumnId[]): ColumnId | undefined {
  return visible.includes("message") ? "message" : visible.at(-1)
}

/** Which edge of `id` its resize handle sits on: the one facing the flexible column, or none for that column. */
export function handleSide(visible: readonly ColumnId[], id: ColumnId): "left" | "right" | null {
  const flex = visible.indexOf(flexColumn(visible)!)
  const index = visible.indexOf(id)
  return index === flex ? null : index < flex ? "right" : "left"
}

/** The graph column is never narrower than its lanes. */
function columnWidth(settings: ColumnSettings, id: ColumnId, graphWidth: number): number {
  const lanes = Math.max(MIN_WIDTH, graphWidth)
  return id === "graph" ? Math.max(lanes, settings.widths.graph ?? 0) : settings.widths[id] ?? DEFAULT_WIDTHS[id]
}

/** The columns shown that fit a table `tableWidth` wide, leaving the message
 * `MESSAGE_ROOM` first. The graph and the message always stay, and a table
 * not yet measured shows every column. */
export function fittedColumns(settings: ColumnSettings, graphWidth: number, tableWidth: number): ColumnId[] {
  const visible = visibleColumns(settings)
  if (tableWidth === 0 || flexColumn(visible) !== "message") return visible
  let room = tableWidth - MESSAGE_ROOM - (visible.includes("graph") ? columnWidth(settings, "graph", graphWidth) : 0)
  return visible.filter(id => {
    if (id === "graph" || id === "message") return true
    const width = columnWidth(settings, id, graphWidth)
    if (width > room) return false
    room -= width
    return true
  })
}

/** The `grid-template-columns` of the `shown` columns, the graph column as
 * wide as its lanes until dragged wider. When the table is narrow, every
 * other column gives way down to its minimum. */
export function gridTemplate(settings: ColumnSettings, shown: readonly ColumnId[], graphWidth: number): string {
  const flex = flexColumn(shown)
  return shown.map(id => id === flex ? `minmax(${MIN_FLEX_WIDTH}px, 1fr)`
    : id === "graph" ? `${columnWidth(settings, id, graphWidth)}px`
    : `minmax(${MIN_WIDTH}px, ${columnWidth(settings, id, graphWidth)}px)`).join(" ")
}
