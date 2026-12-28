import { ChevronDownIcon, ChevronRightIcon, Undo2Icon } from "lucide-react"
import { useId, useMemo, useState } from "react"

import { Sticky } from "#web/components/surfaces/sticky"
import { formatTime } from "@/devices/text"
import { cellAt, rangeAt, sheetAddress, type CellRect } from "@/media/sheet"
import { foldChanges, type ChangedCell, type TurnWrites } from "@/sheet/changes"
import type { Revert, RevertBlock } from "@/sheet/revert"
import { CHANGES, EMPTY_CELL, NO_NET_CHANGE, REVERT_BLOCKS, REVERT_CHANGES, VALUE, formatLine, moreCells } from "./sheet-words"

const ROW = "flex w-full min-w-0 flex-col rounded-md px-2 py-1 text-left hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring"

/** What a view lets Revert these changes do: run `revert`, or nothing for the reason `blocked`. */
export type RevertState = { revert: Revert } | { blocked: RevertBlock }

/** The cells the turn `writes` changed in a workbook, under the title of its session and when it
 * ran. Each row selects its cells through `select`. With `revert`, the list offers Revert these
 * changes, which hands the revert to `onRevert`, or stays disabled and says why. */
export function SheetChanges({
  writes,
  title,
  revert,
  onRevert,
  select,
}: {
  writes: TurnWrites
  title: string
  revert: RevertState | null
  onRevert: (revert: Revert) => void
  select: (sheet: string, rect: CellRect) => void
}) {
  const ids = useId()
  const [open, setOpen] = useState(true)
  const { cells, formats, more } = useMemo(() => foldChanges(writes.outputs), [writes.outputs])
  const count = cells.length + more + formats.reduce((total, format) => total + format.count, 0)
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon
  return (
    <section aria-labelledby={`${ids}-heading`} className="flex shrink-0 flex-col pb-1 text-xs" data-testid="sheet-changes">
      <Sticky className="px-1 pt-1">
        <h3 id={`${ids}-heading`}>
          <button type="button" className="media-action w-full justify-start font-medium" aria-expanded={open} aria-controls={`${ids}-body`} onClick={() => setOpen(!open)}>
            <Chevron className="size-4" />
            {`${CHANGES} (${count})`}
          </button>
        </h3>
      </Sticky>
      <p className="truncate px-3 text-muted-foreground">{writes.at === null ? title : `${title} · ${formatTime(writes.at)}`}</p>
      {open && (
        <div id={`${ids}-body`} className="flex flex-col">
          {revert && (
            <div className="px-1">
              <button
                className="media-action"
                disabled={"blocked" in revert}
                aria-describedby={"blocked" in revert ? `${ids}-blocked` : undefined}
                onClick={() => "revert" in revert && onRevert(revert.revert)}
              >
                <Undo2Icon className="size-4" />
                {REVERT_CHANGES}
              </button>
              {"blocked" in revert && (
                <p id={`${ids}-blocked`} className="px-2 text-muted-foreground">
                  {REVERT_BLOCKS[revert.blocked]}
                </p>
              )}
            </div>
          )}
          <ol aria-label={CHANGES} className="flex flex-col p-1">
            {cells.map((cell) => (
              <CellRow key={`${cell.sheet}!${cell.cell}`} cell={cell} select={select} />
            ))}
            {formats.map(({ sheet, count: formatted, range }) => {
              const at = rangeAt(range)
              return (
                <li key={`${sheet}\n${range}`}>
                  <button type="button" className={ROW} onClick={() => at && select(sheet, at.rect)}>
                    {formatLine(formatted, sheetAddress(sheet, range))}
                  </button>
                </li>
              )
            })}
            {more > 0 && <li className="px-2 py-1 text-muted-foreground">{moreCells(more)}</li>}
            {count === 0 && <li className="px-2 py-1 text-muted-foreground">{NO_NET_CHANGE}</li>}
          </ol>
        </div>
      )}
    </section>
  )
}

/** One changed cell: its address, what was typed into it before and after, and, where a formula
 * shows another value, the values before and after. */
export function CellRow({ cell, select }: { cell: ChangedCell; select: (sheet: string, rect: CellRect) => void }) {
  const at = cellAt(cell.cell)
  const { before, after, values } = cell
  return (
    <li>
      <button type="button" className={ROW} onClick={() => at && select(cell.sheet, { top: at.row, left: at.column, bottom: at.row, right: at.column })}>
        <span className="font-mono">{sheetAddress(cell.sheet, cell.cell)}</span>{" "}
        <span className="break-words">
          {cell.kind === "content" ? (
            <>
              <Typed text={before.input} /> → <Typed text={after.input} />
            </>
          ) : (
            <Typed text={after.input} />
          )}
        </span>
        {values && (
          <>
            {" "}
            <span className="break-words text-muted-foreground">
              {`${VALUE} `}
              <Typed text={values.before} /> → <Typed text={values.after} />
            </span>
          </>
        )}
      </button>
    </li>
  )
}

function Typed({ text }: { text: string }) {
  return text ? text : <em className="text-muted-foreground">{EMPTY_CELL}</em>
}
