import { useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { PixelRatio, Pressable, ScrollView, Text, useWindowDimensions, View, type NativeScrollEvent, type ScrollViewInstance, type TextStyle } from "react-native"

import type { ToolOutput } from "@/acp/structured"
import { AT_END_PX } from "@/chat/follow"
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
  RAW_OUTPUT,
  RESUME,
  ranFor,
  samePrinted,
  sameRun,
  SHOW_FULL_OUTPUT,
  STATUS_SEPARATOR,
  type BackgroundRun,
} from "@/chat/output-box"
import { COPY_LABELS } from "@/chat/row-actions"
import { taskEnding } from "@/chat/shell-view"
import { liveCallOutput } from "@/chat/task-output"
import { settledOutput, STATE_LABELS } from "@/chat/tools/model"
import type { NestedCall } from "@/chat/tools/nested"
import { TranscriptContext } from "@/chat/transcript"
import type { ChatSession, Execution, ToolItem } from "@/chat/types"
import { StoreContext } from "@/store"
import { Clock } from "~/chat/clock"
import { useFramed, type Source } from "@/chat/framed"
import { RowScopeContext } from "~/chat/sheets"
import { MONO } from "~/markdown/fonts"
import { copyText } from "~/ui/clipboard"

/** A box's lines at the reader's font scale of 1: one size and one height for every line, so it grows a whole line at a time. */
export const BOX_LINE_HEIGHT = 16
export const BOX_PADDING = 8
const BOX_FONT_SIZE = 12
/** The least height a row of buttons takes, a finger's. */
const TOUCH_HEIGHT = 44
const TABULAR: TextStyle = { fontVariant: ["tabular-nums"] }
const SCROLL_THROTTLE_MS = 16
/** A box sits under a finger on a phone. */
const COARSE = true
const STATUS_TEXT = "text-xs text-muted-foreground"
const STATUS_ACTION = "min-h-11 justify-center"
const STATUS_ACTION_TEXT = "text-xs text-primary"
const ALWAYS = () => true

/** How a box's command stands, as its status line says: running, since `since` where known, or how it ended. */
export interface BoxStatus {
  running: boolean
  /** What it says before the time, null where something beside the box says it. */
  label: string | null
  since?: number
}

/** How tall one of a box's lines is at the reader's font scale `fontScale`, in whole pixels. */
export function lineHeightAt(fontScale: number): number {
  return PixelRatio.roundToNearestPixel(BOX_LINE_HEIGHT * fontScale)
}

/** How tall a box that shows `lines` lines draws them at font scale `fontScale`. */
export function linesHeight(lines: number, fontScale: number): number {
  return lines * lineHeightAt(fontScale) + 2 * BOX_PADDING
}

/** How tall a box's status line is at font scale `fontScale`: one line of its words, and never less than a finger. */
export function statusHeight(fontScale: number): number {
  return Math.max(TOUCH_HEIGHT, lineHeightAt(fontScale) + 2 * BOX_PADDING)
}

/** A box's lines at font scale `fontScale`, which the box scales itself, so each line is exactly as tall as it counts it. */
function lineStyle(fontScale: number): TextStyle {
  return { ...MONO, fontSize: BOX_FONT_SIZE * fontScale, lineHeight: lineHeightAt(fontScale), includeFontPadding: false }
}

function atEnd({ contentOffset, contentSize, layoutMeasurement }: NativeScrollEvent): boolean {
  return contentSize.height - layoutMeasurement.height - contentOffset.y <= AT_END_PX
}

/** What a command prints, in one box of whole lines that never wrap and
 * scroll sideways. Where `cap` is a number, the box grows a line at a time up
 * to that many while the command runs and never gets shorter while it shows;
 * where null, it fills the height it is given. Its lines are as tall as the
 * reader's font scale makes them. It follows the end of what it shows until
 * the reader drags or flings it back, which pauses it on the lines it showed
 * then, under a pill that resumes it. Under its lines, a status line of its
 * own says how the command stands and how many lines lie above, of all it
 * printed where `printedLines` says how many that is. When the command ends,
 * the same box keeps its height and shows the result from its end, with a
 * switch to all the command printed where `raw` holds more than the result, a
 * copy of what it shows, and `action` beside them. A drag that starts in the
 * box scrolls the box, never the row around it. */
export function OutputBox({
  text,
  printedLines,
  raw = null,
  status,
  cap,
  action,
}: {
  text: string
  printedLines?: number
  raw?: string | null
  status: BoxStatus
  cap: number | null
  action?: ReactNode
}) {
  const { fontScale } = useWindowDimensions()
  const [showsRaw, setShowsRaw] = useState(false)
  const source = showsRaw && raw !== null ? raw : text
  const [held, setHeld] = useState<string | null>(null)
  const paused = held !== null
  const shownText = held ?? boxText(source)
  const lines = lineCount(shownText)
  const [grown, setGrown] = useState(() => grownLines(0, cap ?? 0, lines))
  const height = cap === null || !status.running ? grown : grownLines(grown, cap, lines)
  if (height !== grown) setGrown(height)
  const scroll = useRef<ScrollViewInstance>(null)
  const gesture = useRef({ dragging: false, flinging: false })
  const [ran, setRan] = useState(status.running)
  if (ran !== status.running) {
    setRan(status.running)
    if (!status.running) setHeld(null)
  }
  useEffect(() => {
    if (!status.running) gesture.current = { dragging: false, flinging: false }
  }, [status.running])
  useEffect(() => {
    if (!paused) scroll.current?.scrollToEnd({ animated: false })
  }, [paused])
  const resume = () => {
    gesture.current = { dragging: false, flinging: false }
    setHeld(null)
  }
  const switchRaw = () => {
    resume()
    setShowsRaw(!showsRaw)
  }
  const above = cap === null || paused ? null : aboveText(lines, height, status.running ? printedLines : undefined)
  return (
    <View
      testID="output-box"
      className={`rounded-md bg-muted ${cap === null ? "flex-1" : ""}`}
      onMoveShouldSetResponder={ALWAYS}
      onResponderTerminationRequest={ALWAYS}
    >
      <ScrollView
        ref={scroll}
        testID="output-box-scroll"
        accessibilityLabel={status.running ? LIVE_OUTPUT : COMMAND_OUTPUT}
        style={cap === null ? undefined : { height: linesHeight(height, fontScale) }}
        className={cap === null ? "flex-1" : undefined}
        contentContainerStyle={{ padding: BOX_PADDING }}
        nestedScrollEnabled
        onContentSizeChange={() => {
          if (!paused) scroll.current?.scrollToEnd({ animated: false })
        }}
        onScrollBeginDrag={() => {
          gesture.current.dragging = true
        }}
        onScrollEndDrag={() => {
          gesture.current.dragging = false
        }}
        onMomentumScrollBegin={() => {
          gesture.current.flinging = true
        }}
        onMomentumScrollEnd={() => {
          gesture.current.flinging = false
        }}
        onScroll={({ nativeEvent }) => {
          if (!gesture.current.dragging && !gesture.current.flinging) return
          if (atEnd(nativeEvent)) setHeld(null)
          else setHeld((previous) => previous ?? shownText)
        }}
        scrollEventThrottle={SCROLL_THROTTLE_MS}
      >
        <ScrollView horizontal nestedScrollEnabled>
          <Text testID="output-box-text" selectable allowFontScaling={false} style={lineStyle(fontScale)} className={lines === 0 ? "text-muted-foreground" : "text-foreground"}>
            {lines === 0 ? (status.running ? NO_OUTPUT_YET : NO_OUTPUT) : shownText}
          </Text>
        </ScrollView>
      </ScrollView>
      <View testID="output-box-status" style={{ height: statusHeight(fontScale) }} className="flex-row items-center gap-3 px-2">
        <Text numberOfLines={1} style={TABULAR} className={STATUS_TEXT}>
          {status.label}
          {status.running && status.since !== undefined && (
            <>
              {status.label !== null && STATUS_SEPARATOR}
              <Clock since={status.since} format={formatClock} testID="output-box-clock" className={STATUS_TEXT} />
            </>
          )}
        </Text>
        {above !== null && (
          <Text numberOfLines={1} style={TABULAR} className={`min-w-0 shrink ${STATUS_TEXT}`}>
            {above}
          </Text>
        )}
        <View className="flex-1" />
        {!status.running && raw !== null && (
          <Pressable testID="output-box-raw" accessibilityRole="switch" accessibilityState={{ checked: showsRaw }} onPress={switchRaw} className={STATUS_ACTION}>
            <Text numberOfLines={1} className={`${STATUS_ACTION_TEXT} ${showsRaw ? "underline" : ""}`}>{RAW_OUTPUT}</Text>
          </Pressable>
        )}
        {!status.running && lines > 0 && (
          <Pressable testID="output-box-copy" accessibilityRole="button" accessibilityLabel={COPY_LABELS.copyOutput} onPress={() => void copyText(source)} className={STATUS_ACTION}>
            <Text numberOfLines={1} className={STATUS_ACTION_TEXT}>{COPY_LABELS.copy}</Text>
          </Pressable>
        )}
        {action}
      </View>
      {paused && (
        <View testID="output-box-pill" className="absolute right-2 top-1 flex-row items-center rounded-full border border-border bg-background px-3">
          <Text className={STATUS_TEXT}>
            {PAUSED}
            {STATUS_SEPARATOR}
          </Text>
          <Pressable accessibilityRole="button" onPress={resume} className={STATUS_ACTION}>
            <Text className={STATUS_ACTION_TEXT}>{RESUME}</Text>
          </Pressable>
        </View>
      )}
    </View>
  )
}

/** The switch from a box to the body that draws its command's result in full. */
export function FullOutputAction({ onPress }: { onPress: () => void }) {
  return (
    <Pressable testID="output-box-full" accessibilityRole="button" onPress={onPress} className={STATUS_ACTION}>
      <Text className={STATUS_ACTION_TEXT}>{SHOW_FULL_OUTPUT}</Text>
    </Pressable>
  )
}

/** The store's session `sessionId` as a source a box reads at most once a frame, or null where there is none. */
export function useSessionSource(sessionId: string | undefined): Source<ChatSession | undefined> | null {
  const store = useContext(StoreContext)
  return useMemo(
    () => (store === null || sessionId === undefined ? null : { subscribe: store.subscribe, get: () => store.getState().sessions[sessionId] }),
    [store, sessionId]
  )
}

/** The session around the rows, which background tasks run in, and the conversation of it the rows are. */
function useRunSource(): { source: Source<ChatSession | undefined> | null; lane: string | null } {
  const scope = useContext(RowScopeContext)
  return { source: useSessionSource(scope?.sessionId), lane: scope?.lane ?? null }
}

/** Whether a shell call's box shows, and the way to hand it to the body that draws its result in full. */
export interface OutputBoxHold {
  held: boolean
  release: () => void
}

/** Where a shell call `callId` that `boxes` its output shows it: in its box
 * from when its command prints, and while it goes on in the background, then
 * for as long as the row stays drawn. */
export function useOutputBox(boxes: boolean, execution: Execution, callId: string | undefined): OutputBoxHold {
  const { source, lane } = useRunSource()
  const backgrounded = useFramed(
    boxes ? source : null,
    (session) => boxes && session !== undefined && callId !== undefined && liveCallOutput(session, callId, lane ?? undefined) !== null,
    `${boxes}:${callId}:${lane}`
  )
  const live = boxes && (printing(execution) || backgrounded)
  const [held, setHeld] = useState(live)
  if (live && !held) setHeld(true)
  return { held, release: () => setHeld(false) }
}

/** How a command that moved to the background or started there stands: running, then how its task ended. */
function runStatus(run: BackgroundRun): BoxStatus {
  return run.running ? { running: true, label: STATE_LABELS.running } : { running: false, label: taskEnding(run.report) }
}

/** The background run of the call `callId` of the conversation around it, read at most once a frame, once its call stopped `running`. */
function useBackgroundRun(callId: string | undefined, running: boolean): BackgroundRun | null {
  const { source, lane } = useRunSource()
  return useFramed(source, (session) => (running || callId === undefined ? null : backgroundRun(session, callId, lane)), `${callId}:${lane}:${running}`, sameRun)
}

/** The box of the shell call `item` on a row of its own: what it prints while
 * it runs, read at most once a frame so its row never draws for it, then its
 * result and how it ended, by its header's `qualifier` where that says, with
 * `release` to hand it to the body that draws it in full. A call that moved
 * to the background, or started there, goes on showing what its task prints,
 * then how the task ended. */
export function CallOutputBox({ item, qualifier, release }: { item: ToolItem; qualifier: string | null; release?: () => void }) {
  const { call } = item
  const transcript = useContext(TranscriptContext)
  const running = printing(call.execution)
  const printed = useFramed(transcript, (state) => (state === undefined ? NOTHING_PRINTED : printedOf(state, item.key)), item.key, samePrinted)
  const run = useBackgroundRun(item.id, running)
  const cap = boxCap(false, COARSE)
  if (running) {
    return <OutputBox text={printed.text} printedLines={printed.lines} cap={cap} status={{ running: true, label: STATE_LABELS[call.execution], since: call.startedAt }} />
  }
  if (run !== null) return <OutputBox text={run.text} printedLines={run.lines} cap={cap} status={runStatus(run)} />
  const output = settledOutput(call)
  const ending = boxEnding(qualifier, output, call.execution)
  return (
    <OutputBox
      text={endedText(call, output)}
      raw={endedRawText(output)}
      cap={cap}
      status={{ running: false, label: endingText(ending, ranFor(output, call.durationMs)) }}
      action={release && <FullOutputAction onPress={release} />}
    />
  )
}

/** The box of a shell call a batch or snippet ran: what it prints while it
 * runs, as its runner's row keeps it, then its result, or what its task
 * prints and how it ended where it went on in the background. */
export function NestedOutputBox({ call, output }: { call: NestedCall; output: ToolOutput | null }) {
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
  const cap = boxCap(true, COARSE)
  if (running) return <OutputBox text={printed.text} printedLines={printed.lines} cap={cap} status={{ running: true, label: STATE_LABELS[call.execution] }} />
  if (run !== null) return <OutputBox text={run.text} printedLines={run.lines} cap={cap} status={runStatus(run)} />
  return (
    <OutputBox
      text={nestedEndedText(output, call.error, printed.text)}
      raw={endedRawText(output)}
      cap={cap}
      status={{ running: false, label: endingText(commandEnding(output, call.execution), ranFor(output, call.durationMs)) }}
    />
  )
}
