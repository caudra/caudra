import { useContext, useMemo } from "react"

import { Streaming } from "@/chat/streaming"
import { useSnippetParser } from "#web/hooks/use-snippet-parser"
import { draftedWrites, type DraftBook, type DraftedWrite } from "@/sheet/draft"

export const SHOWN_ROWS = 20
export const SHOWN_COLUMNS = 8
const SEPARATOR = " · "

/** What a draft's caption says it writes, and where. */
export function writingTo(book: DraftBook, anchor: string): string {
  return "path" in book ? `Writing to ${book.path} at ${anchor}` : `Writing to the workbook in ${book.variable} at ${anchor}`
}

/** What a draft holds past the rows and columns it shows. */
export function moreCells(rows: number, columns: number): string {
  const parts = [
    rows > 0 && `${rows.toLocaleString()} more ${rows === 1 ? "row" : "rows"}`,
    columns > 0 && `${columns.toLocaleString()} more ${columns === 1 ? "column" : "columns"}`,
  ]
  return parts.filter(Boolean).join(SEPARATOR)
}

function widestOf(rows: string[][]): number {
  return Math.max(...rows.map((row) => row.length))
}

/** The sheet writes a snippet that has yet to run would make, each as the first cells it writes,
 * greyed: they are what the model wrote so far, and nothing is in the file yet. */
export function SheetDrafts({ source }: { source: string }) {
  const parser = useSnippetParser()
  const busy = useContext(Streaming)
  const writes = useMemo(() => (parser ? draftedWrites(source, parser) : []), [source, parser])
  return writes.map((write, index) => <SheetDraft key={index} write={write} busy={busy} />)
}

function SheetDraft({ write, busy }: { write: DraftedWrite; busy: boolean }) {
  const rows = write.rows.slice(0, SHOWN_ROWS)
  const columns = Math.min(widestOf(rows), SHOWN_COLUMNS)
  const more = moreCells(write.rows.length - rows.length + write.more.rows, widestOf(write.rows) + write.more.columns - columns)
  return (
    <figure className="tool-sheet-draft" aria-busy={busy}>
      <figcaption className="tool-caption">{writingTo(write.book, write.anchor)}</figcaption>
      <div className="tool-sheet-draft-cells">
        <table>
          <tbody>
            {rows.map((row, rowIndex) => (
              <tr key={rowIndex}>
                {Array.from({ length: columns }, (_, column) => (
                  <td key={column} title={row[column]}>
                    {row[column]}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {more && <p className="text-muted-foreground">{more}</p>}
    </figure>
  )
}
