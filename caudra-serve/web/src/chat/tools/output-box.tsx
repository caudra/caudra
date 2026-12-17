import { memo, useCallback, useContext, useMemo, useRef, useState, type CSSProperties, type MouseEvent, type ReactNode, type Ref, type UIEvent } from "react"

import { ParentContext, useParent } from "#web/chat/children/source"
import { Clock } from "#web/chat/clock-leaf"
import { WrapTextIcon } from "lucide-react"
import { useWordWrap } from "#web/workbench/word-wrap-setting"
import { WRAP_LINES } from "#web/chat/code-block"
import { useFramed } from "@/chat/framed"
import { useFollowingWindow } from "#web/chat/following-window"
import { useHeldInSight } from "#web/chat/near"
import { Button } from "#web/components/ui/button"
import { useCoarsePointer } from "#web/hooks/use-mobile"
import { copy } from "#web/lib/clipboard"
import {
  aboveText,
  backgroundRun,
  boxCap,
  boxEnding,
  boxText,
  COMMAND_OUTPUT,
  commandEnding,
  endedRawText,
  endedText,
  endingText,
  formatClock,
  grownLines,
  lineBand,
  lineCount,
  LIVE_OUTPUT,
  nestedEndedText,
  nestedPrinted,
  NO_OUTPUT,
  NO_OUTPUT_YET,
  NOTHING_PRINTED,
  PAUSED,
  printedOf,
  printing,
  ranFor,
  sameChunk,
  samePrinted,
  sameRun,
  RAW_OUTPUT,
  RESUME,
  roomPieces,
  SHOW_FULL_OUTPUT,
  STATUS_SEPARATOR,
  widestLine,
  type BackgroundRun,
  type LinesInView,
} from "@/chat/output-box"
import { COPY_LABELS } from "@/chat/row-actions"
import { taskEnding } from "@/chat/shell-view"
import { liveCallOutput } from "@/chat/task-output"
import { settledOutput, STATE_LABELS } from "@/chat/tools/model"
import type { NestedCall } from "@/chat/tools/nested"
import { ServicesContext, TranscriptContext } from "@/chat/transcript"
import type { Execution, ToolItem } from "@/chat/types"
import type { ToolOutput } from "@/acp/structured"

/** The CSS variables a box's height counts in: its lines, and the room its scrollbar takes under them. */
const BOX_LINES_VAR = "--box-lines"
const BOX_GUTTER_VAR = "--box-gutter"
const ROOM_LINES_VAR = "--room-lines"
const BOX_COLUMNS_VAR = "--box-columns"
const STATUS_ACTION = "h-auto p-0"
const RAW_TOGGLE = `${STATUS_ACTION} aria-pressed:underline`

/** How a box's command stands, as its status line says: running, since `since` where known, or how it ended. */
export interface BoxStatus {
  running: boolean
  /** What it says before the time, null where something beside the box says it. */
  label: string | null
  since?: number
}

/** What a command prints, in one box of whole lines that never wrap. Where
 * `cap` is a number, the box grows a line at a time up to that many while the
 * command runs and never gets shorter while it shows; where null, it fills
 * the height it is given. It follows the end of what it shows. Once the
 * reader clicked or focused inside it, scrolling it back pauses it a whole
 * line at a time, and a pill over it resumes it; a scroll the reader did not
 * make never pauses it. Under its lines, a status line of its own says how
 * the command stands and how many lines lie above, of all it printed where
 * `printedLines` says how many that is. When the command ends, the same box
 * keeps its height and shows the result from its end, with a switch to all
 * the command printed where `raw` holds more than the result, a copy of all
 * it shows as the command gave it, and `action` beside them. A long result
 * draws only the lines in view and some around them. */
export function OutputBox({
  text,
  printedLines,
  raw = null,
  status,
  cap,
  action,
  ref,
}: {
  text: string
  printedLines?: number
  raw?: string | null
  status: BoxStatus
  cap: number | null
  action?: ReactNode
  ref?: Ref<HTMLDivElement>
}) {
  const [showsRaw, setShowsRaw] = useState(false)
  const [wrap, setWrap] = useWordWrap()
  const source = showsRaw && raw !== null ? raw : text
  const shownText = boxText(source)
  const lines = lineCount(shownText)
  const [grown, setGrown] = useState(() => grownLines(0, cap ?? 0, lines))
  const height = cap === null || !status.running ? grown : grownLines(grown, cap, lines)
  if (height !== grown) setGrown(height)
  const window = useFollowingWindow(shownText, true, cap === null)
  const { ref: follow, onScroll: pauseOnScroll, ...capture } = window.props
  const scroller = useRef<HTMLElement | null>(null)
  const [gutter, setGutter] = useState(0)
  const attach = useCallback(
    (node: HTMLElement | null) => {
      follow(node)
      scroller.current = node
      if (node !== null) setGutter(node.offsetHeight - node.clientHeight)
    },
    [follow]
  )
  const [ran, setRan] = useState(status.running)
  if (ran !== status.running) {
    setRan(status.running)
    if (!status.running) window.resume()
  }
  const shownLines = useMemo(() => (window.shown === "" ? [] : window.shown.split("\n")), [window.shown])
  const [view, setView] = useState<LinesInView | null>(null)
  const band = wrap ? null : lineBand(shownLines.length, !status.running, view, cap)
  const windowed = band !== null
  const columns = useMemo(() => (windowed ? widestLine(shownLines) : undefined), [windowed, shownLines])
  const onScroll = (event: UIEvent<HTMLElement>) => {
    pauseOnScroll(event)
    if (band === null) return
    const seen = linesInView(event.currentTarget)
    setView((previous) => (previous !== null && sameChunk(previous, seen) ? previous : seen))
  }
  const above = wrap || cap === null || window.paused ? null : aboveText(shownLines.length, height, status.running ? printedLines : undefined)
  const resume = (event: MouseEvent<HTMLButtonElement>) => {
    const focused = event.currentTarget === document.activeElement
    window.resume()
    if (focused) scroller.current?.focus({ preventScroll: true })
  }
  const switchRaw = () => {
    window.resume()
    setView(null)
    setShowsRaw(!showsRaw)
  }
  const style = cap === null ? undefined : ({ [BOX_LINES_VAR]: height, "--box-cap": cap, [BOX_GUTTER_VAR]: `${gutter}px` } as CSSProperties)
  return (
    <div ref={ref} className="output-box" data-testid="output-box" data-running={status.running} data-fill={cap === null || undefined} style={style}>
      <div ref={attach} className="output-box-scroll" data-wrap={wrap || undefined} role="group" aria-label={status.running ? LIVE_OUTPUT : COMMAND_OUTPUT} onScroll={onScroll} {...capture}>
        {shownLines.length === 0 ? (
          <p className="output-box-text output-box-empty">{status.running ? NO_OUTPUT_YET : NO_OUTPUT}</p>
        ) : wrap ? (
          <pre className="output-box-text">{window.shown}</pre>
        ) : (
          <BoxLines lines={shownLines} start={band?.start ?? 0} end={band?.end ?? shownLines.length} columns={columns} />
        )}
      </div>
      <p className="output-box-status" data-testid="output-box-status">
        <span className="output-box-state">
          {status.label}
          {status.running && status.since !== undefined && (
            <>
              {status.label !== null && STATUS_SEPARATOR}
              <Clock since={status.since} format={formatClock} />
            </>
          )}
        </span>
        {above !== null && <span className="output-box-above">{above}</span>}
        <Button type="button" variant="ghost" size="icon-xs" aria-label={WRAP_LINES} title={WRAP_LINES} aria-pressed={wrap} onClick={() => setWrap(!wrap)}>
          <WrapTextIcon />
        </Button>
        {!status.running && raw !== null && (
          <Button type="button" variant="link" size="xs" className={RAW_TOGGLE} aria-pressed={showsRaw} onClick={switchRaw} data-testid="output-box-raw">
            {RAW_OUTPUT}
          </Button>
        )}
        {!status.running && shownLines.length > 0 && (
          <Button type="button" variant="link" size="xs" className={STATUS_ACTION} onClick={() => copy(source, COPY_LABELS.copyOutput, true)} data-testid="output-box-copy">
            {COPY_LABELS.copy}
          </Button>
        )}
        {action}
      </p>
      {window.paused && (
        <p className="output-box-pill" data-testid="output-box-pill">
          {PAUSED}
          {STATUS_SEPARATOR}
          <Button type="button" variant="link" size="xs" className="h-auto px-0 pointer-coarse:min-h-11" onClick={resume}>
            {RESUME}
          </Button>
        </p>
      )}
    </div>
  )
}

function linesInView(node: HTMLElement): LinesInView {
  const line = parseFloat(getComputedStyle(node).lineHeight)
  return { first: Math.floor(node.scrollTop / line), fit: Math.ceil(node.clientHeight / line) }
}

/** The lines `[start, end)` of `lines`, each a snap point, with room for the
 * rest above and below in whole lines, and as wide as `columns` where it
 * leaves some out, so the box scrolls either way as though it drew them all.
 * It draws again only when what it shows changes. */
const BoxLines = memo(function BoxLines({ lines, start, end, columns }: { lines: string[]; start: number; end: number; columns: number | undefined }) {
  return (
    <pre className="output-box-text" style={columns === undefined ? undefined : ({ [BOX_COLUMNS_VAR]: columns } as CSSProperties)}>
      <Room from={0} to={start} />
      {lines.slice(start, end).map((line, index) => (
        <span key={start + index} className="output-box-line">
          {line}
        </span>
      ))}
      <Room from={end} to={lines.length} />
    </pre>
  )
})

function Room({ from, to }: { from: number; to: number }) {
  return roomPieces(from, to).map(({ at, lines }) => <span key={at} className="output-box-room" aria-hidden style={{ [ROOM_LINES_VAR]: lines } as CSSProperties} />)
}

/** The switch from a box to the body that draws its command's result in full. */
export function FullOutputAction({ onClick }: { onClick: () => void }) {
  return (
    <Button type="button" variant="link" size="xs" className={STATUS_ACTION} onClick={onClick} data-testid="output-box-full">
      {SHOW_FULL_OUTPUT}
    </Button>
  )
}

export type OutputBoxHold = ReturnType<typeof useHeldInSight<HTMLDivElement>>

/** Where a shell call `callId` that `boxes` its output shows it: in its box
 * from when its command prints, and while it goes on in the background, then
 * until the box leaves the view. */
export function useOutputBox(boxes: boolean, execution: Execution, callId: string | undefined): OutputBoxHold {
  const { lane } = useContext(ServicesContext)
  const backgrounded = useParent((session) => boxes && session !== undefined && callId !== undefined && liveCallOutput(session, callId, lane) !== null)
  return useHeldInSight<HTMLDivElement>(boxes && (printing(execution) || backgrounded))
}

/** How a command that moved to the background or started there stands: running, then how its task ended. */
function runStatus(run: BackgroundRun): BoxStatus {
  return run.running ? { running: true, label: STATE_LABELS.running } : { running: false, label: taskEnding(run.report) }
}

/** The background run of the call `callId` of the conversation around it, read at most once a frame, once its call stopped `running`. */
function useBackgroundRun(callId: string | undefined, running: boolean): BackgroundRun | null {
  const parent = useContext(ParentContext)
  const { lane = null } = useContext(ServicesContext)
  return useFramed(parent, (session) => (running || callId === undefined ? null : backgroundRun(session, callId, lane)), `${callId}:${lane}:${running}`, sameRun)
}

/** The box of the shell call `item` on a row of its own: what it prints while
 * it runs, read at most once a frame so its row never draws for it, then its
 * result and how it ended, by its header's `qualifier` where that says, with
 * `release` to hand it to the body that draws it in full. A call that moved
 * to the background, or started there, goes on showing what its task prints,
 * then how the task ended. */
export function CallOutputBox({ item, qualifier, release, ref }: { item: ToolItem; qualifier: string | null; release?: () => void; ref?: Ref<HTMLDivElement> }) {
  const { call } = item
  const transcript = useContext(TranscriptContext)
  const running = printing(call.execution)
  const printed = useFramed(transcript, (state) => (state === undefined ? NOTHING_PRINTED : printedOf(state, item.key)), item.key, samePrinted)
  const run = useBackgroundRun(item.id, running)
  const cap = boxCap(false, useCoarsePointer())
  if (running) {
    return <OutputBox ref={ref} text={printed.text} printedLines={printed.lines} cap={cap} status={{ running: true, label: STATE_LABELS[call.execution], since: call.startedAt }} />
  }
  if (run !== null) return <OutputBox ref={ref} text={run.text} printedLines={run.lines} cap={cap} status={runStatus(run)} />
  const output = settledOutput(call)
  const ending = boxEnding(qualifier, output, call.execution)
  return (
    <OutputBox
      ref={ref}
      text={endedText(call, output)}
      raw={endedRawText(output)}
      cap={cap}
      status={{ running: false, label: endingText(ending, ranFor(output, call.durationMs)) }}
      action={release && <FullOutputAction onClick={release} />}
    />
  )
}

/** The box of a shell call a batch or snippet ran: what it prints while it
 * runs, as its runner's row keeps it, then its result, or what its task
 * prints and how it ended where it went on in the background. */
export function NestedOutputBox({ call, output, ref }: { call: NestedCall; output: ToolOutput | null; ref?: Ref<HTMLDivElement> }) {
  const transcript = useContext(TranscriptContext)
  const runner = call.ranBy
  const running = printing(call.execution)
  const printed = useFramed(
    transcript,
    (state) => (state === undefined || runner === undefined ? NOTHING_PRINTED : nestedPrinted(state, runner.key, runner.id)),
    `${runner?.key}:${runner?.id}`,
    samePrinted
  )
  const run = useBackgroundRun(runner?.id, running)
  const cap = boxCap(true, useCoarsePointer())
  if (running) return <OutputBox ref={ref} text={printed.text} printedLines={printed.lines} cap={cap} status={{ running: true, label: STATE_LABELS[call.execution] }} />
  if (run !== null) return <OutputBox ref={ref} text={run.text} printedLines={run.lines} cap={cap} status={runStatus(run)} />
  return (
    <OutputBox
      ref={ref}
      text={nestedEndedText(output, call.error, printed.text)}
      raw={endedRawText(output)}
      cap={cap}
      status={{ running: false, label: endingText(commandEnding(output, call.execution), ranFor(output, call.durationMs)) }}
    />
  )
}
