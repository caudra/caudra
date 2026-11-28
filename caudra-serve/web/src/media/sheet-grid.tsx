import type { SheetPreview } from "@/media/schema"
import { previewAxes, previewRange } from "@/media/sheet"

const HEADER = "bg-muted px-2 py-1 font-normal text-muted-foreground tabular-nums"

/** The top left of a sheet as a `sheet` call left it, with the sheet's own column letters and
 * row numbers. */
export function SheetGrid({ preview }: { preview: SheetPreview }) {
  const { columns, rows } = previewAxes(preview)
  return (
    <div className="w-fit max-w-full overflow-x-auto rounded-md border">
      <table aria-label={previewRange(preview)} className="border-collapse text-xs" data-testid="sheet-grid">
        <thead>
          <tr>
            <th className={HEADER} />
            {columns.map((column) => (
              <th key={column} scope="col" className={`${HEADER} border-l`}>
                {column}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {preview.rows.map((cells, index) => (
            <tr key={rows[index]} className="border-t">
              <th scope="row" className={`${HEADER} text-right`}>
                {rows[index]}
              </th>
              {columns.map((column, at) => (
                <td key={column} className="border-l px-2 py-1" title={cells[at] || undefined}>
                  <span className="block max-w-48 truncate">{cells[at]}</span>
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
