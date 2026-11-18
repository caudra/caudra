import { useMemo, useRef } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"

import { parseDelimited, TABLE_COLUMNS } from "./delimited"
import { Download } from "./download"
import type { FileMedia } from "@/media/model"
import { usePreviewText } from "./resource"

const ROW_HEIGHT = 36
const WIDTH_SAMPLE = 100
const MIN_COLUMN_WIDTH = 120
const MAX_COLUMN_WIDTH = 320
const CELL_PADDING = 24
const CHARACTER_WIDTH = 8

export default function TablePreview({ item, contents }: { item: FileMedia; contents?: string }) {
  const { text, truncated, error } = usePreviewText(item, contents)
  const parsed = useMemo(() => {
    if (text === undefined) return null
    try {
      return { table: parseDelimited(text, item.kind === "tsv" ? "\t" : ",", truncated) }
    } catch (error) {
      return { error: error instanceof Error ? error.message : "Could not parse this table." }
    }
  }, [text, truncated, item.kind])
  const table = parsed?.table
  const scroll = useRef<HTMLDivElement>(null)
  const rows = useVirtualizer({
    count: table?.rows.length ?? 0,
    getScrollElement: () => scroll.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 6
  })
  const widths = useMemo(
    () =>
      table?.headers.map((header, column) =>
        Math.min(
          MAX_COLUMN_WIDTH,
          Math.max(
            MIN_COLUMN_WIDTH,
            CELL_PADDING +
              CHARACTER_WIDTH *
                Math.max(
                  header.length,
                  ...table.rows.slice(0, WIDTH_SAMPLE).map((row) => row[column]?.length ?? 0)
                )
          )
        )
      ) ?? [],
    [table]
  )
  const template = widths.map((width) => `${width}px`).join(" ")
  const rowStyle = {
    display: "grid",
    gridTemplateColumns: template,
    minWidth: "100%",
    width: widths.reduce((a, b) => a + b, 0),
    height: ROW_HEIGHT
  }
  return (
    <section
      className="flex min-h-0 flex-1 flex-col"
      aria-label={`${item.kind.toUpperCase()} preview`}
    >
      <div className="media-toolbar">
        <span className="flex-1 text-xs" role="status">
          {table
            ? table.truncated
              ? `Showing the first ${table.rows.length.toLocaleString()} rows · preview limit reached`
              : `${table.rows.length.toLocaleString()} rows`
            : "Table"}
          {table?.columnsCapped && ` · first ${TABLE_COLUMNS} columns`}
        </span>
        <Download source={item.source} title={item.title} contents={contents} />
      </div>
      {!table ? (
        <p className="media-placeholder" role="status">
          {error ?? parsed?.error ?? "Loading table…"}
        </p>
      ) : (
        <div
          ref={scroll}
          className="min-h-0 flex-1 overflow-auto overscroll-contain"
          tabIndex={0}
          aria-label="Table rows"
        >
          <div
            role="table"
            aria-label={item.title}
            aria-rowcount={table.rows.length + 1}
            aria-colcount={table.headers.length}
          >
            <div
              role="row"
              aria-rowindex={1}
              className="sticky top-0 z-10 border-b bg-muted"
              style={rowStyle}
            >
              {table.headers.map((header, index) => (
                <div
                  key={index}
                  role="columnheader"
                  className="truncate border-r px-3 py-2 text-xs font-medium"
                  title={header}
                >
                  {header}
                </div>
              ))}
            </div>
            <div style={{ height: rows.getTotalSize(), position: "relative" }}>
              {rows.getVirtualItems().map((row) => (
                <div
                  key={row.key}
                  role="row"
                  aria-rowindex={row.index + 2}
                  className="absolute top-0 border-b odd:bg-muted/30"
                  style={{ ...rowStyle, transform: `translateY(${row.start}px)` }}
                >
                  {table.headers.map((_, column) => (
                    <div
                      key={column}
                      role="cell"
                      className="truncate border-r px-3 py-2 font-mono text-xs"
                      title={table.rows[row.index][column]}
                    >
                      {table.rows[row.index][column]}
                    </div>
                  ))}
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </section>
  )
}
