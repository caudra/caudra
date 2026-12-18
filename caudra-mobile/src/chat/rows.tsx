import type { LucideIcon } from "lucide-react-native"
import { createContext, memo, useContext, useRef, useState } from "react"
import { Pressable, Text, View } from "react-native"

import { ABOUT_FORM, aboutTask, askedFrom, NEW_THREAD } from "@/btw/words"
import { brief } from "@/chat/budget"
import { runsCalls } from "@/chat/child-calls"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { formatElapsed } from "@/chat/clock"
import { headerDecisions, loudDecisions } from "@/chat/decisions"
import { NOTICES_NOUN, observationParts } from "@/chat/observation"
import { isSecretAsk } from "@/chat/question"
import { liveReasoningSummary, reasoningSummary, thoughtHeader } from "@/chat/reasoning-summary"
import { boxedHeader, boxesOutput } from "@/chat/output-box"
import { useStreaming } from "@/chat/streaming"
import type { GroupRow, NoticeGroupRow, TimelineRow } from "@/chat/timeline"
import { ROW_LABELS } from "@/chat/row-actions"
import { headerOf, rowName, STATE_LABELS, tierOf } from "@/chat/tools/model"
import { useOpen } from "@/chat/tools/pins"
import { toolEntry } from "@/chat/tools/registry"
import { workSummary } from "@/chat/tools/summary"
import { useItem, useMessageText, useShownItem, useTools, useTranscript } from "@/chat/transcript"
import type { Ask, AsidePrompt, ChatItem, NoticeItem, RequestId, ToolCallState } from "@/chat/types"
import { documentMedia, isInline, outputMedia, type MediaItem } from "@/media/model"
import { NoticeLine, PromptText } from "~/chat/row-details"
import { Markdown } from "~/markdown/markdown"
import { Clock } from "~/chat/clock"
import { DecisionChips } from "~/chat/decisions"
import { MediaList } from "~/chat/media"
import { OpenOutputButton, useOpenOutput } from "~/chat/open-output"
import { useFoldKey } from "~/chat/services"
import { RowActions } from "~/chat/row-sheet"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { ToolBody } from "~/chat/tools/body"
import { DeferredBody } from "~/chat/tools/deferred"
import { Delegated } from "~/chat/tools/delegated"
import { BodyButton } from "~/chat/tools/kit"
import { ActivityIcon, Fold, ToolLine } from "~/chat/tools/line"
import { useOutputBox } from "~/chat/tools/output-box"
import { Icon } from "~/ui/icon"
import { icons, toolIcons } from "~/ui/icons"
import { StatusPill } from "~/ui/status-pill"
import { OpenFileAction } from "~/workbench/open-file-action"

const NOTICE_COLORS = {
  info: "text-muted-foreground", warning: "text-amber-700 dark:text-amber-400", error: "text-destructive",
  success: "text-emerald-700 dark:text-emerald-400", autopilot: "text-primary",
}
const ASK_KINDS: Record<Ask["kind"], string> = { permission: "Permission", form: "Question", question: "Question" }
const SECRET_ASK = "Secret"
const ANSWER_ASK = "Answer"
const ASK_CLOSED = "Closed"
const COMPACTING = "Compacting context…"
const COMPACTED = "Context compacted"
const BACKGROUND_TASK = "Background task"
export const EVENT_DETAILS = "Additional event details"
export const LOAD_DETAILS = "Load details"
const TIME_SEPARATOR = " · "
/** How many layers peek out under a folded stack of notices at most. */
const MAX_STACK_LAYERS = 2
const NO_MEDIA: MediaItem[] = []
const AGENT_NAME = "Caudra"
const CHILD_NAME = "Subagent"

/** Opens the sheet that answers the ask `requestId`. */
export const AttendAsk = createContext<(requestId: RequestId) => void>(() => undefined)

function messageOf(item: ChatItem | undefined) {
  return item?.type === "message" ? item : undefined
}

const MessageText = memo(function MessageText({ id }: { id: string }) {
  return <Markdown text={useMessageText(id)} streaming={useStreaming(id)} />
})

function ReplyHeading({ id }: { id: string }) {
  const scope = useContext(RowScopeContext)
  const live = useStreaming(id)
  const model = useTranscript((transcript) => messageOf(transcript.entities[id])?.model)
  if (!scope) return null
  return (
    <View className="flex-row items-center gap-2">
      <ActivityIcon icon={icons.chats} running={live} />
      <Text accessibilityRole="header" className="text-sm font-semibold text-foreground">{scope.nested ? CHILD_NAME : AGENT_NAME}</Text>
      {model && <Text numberOfLines={1} ellipsizeMode="middle" className="shrink text-xs text-muted-foreground">{model}</Text>}
    </View>
  )
}

/** The line that parts a side conversation from the one before it. */
function ThreadBreak() {
  return (
    <View testID="btw-thread-break" className="mb-2 flex-row items-center gap-2">
      <View className="h-px flex-1 bg-border" />
      <Text className="text-xs text-muted-foreground">{NEW_THREAD}</Text>
      <View className="h-px flex-1 bg-border" />
    </View>
  )
}

/** Who asked a side question, and what about, over its text. */
function AsideFacts({ aside }: { aside: AsidePrompt }) {
  return <>
    {aside.from !== undefined && <Text testID="btw-from" className="text-xs text-muted-foreground">{askedFrom(aside.from)}</Text>}
    {aside.clarifying && <Text testID="btw-clarifying" className="text-xs text-muted-foreground">{ABOUT_FORM}</Text>}
    {aside.taskId !== undefined && <Text testID="btw-task" className="text-xs text-muted-foreground">{aboutTask(aside.taskId)}</Text>}
  </>
}

const MessageRow = memo(function MessageRow({ id, prompt }: { id: string; prompt: boolean }) {
  const media = useTranscript((transcript) => messageOf(transcript.entities[id])?.media) ?? NO_MEDIA
  const decisions = useTranscript((transcript) => messageOf(transcript.entities[id])?.decisions)
  const aside = useTranscript((transcript) => (prompt ? messageOf(transcript.entities[id])?.aside : undefined))
  const label = prompt ? ROW_LABELS.prompt : ROW_LABELS.reply
  return <>
    {aside?.threadBreak && <ThreadBreak />}
    <RowActions target={{ kind: "item", key: id }} label={label}>
      {(open) => (
        <Pressable
          testID={aside ? "btw-exchange" : prompt ? "user-message" : "agent-message"}
          accessible={false}
          onLongPress={open}
          className={prompt ? `max-w-[92%] gap-2 self-end rounded-2xl rounded-br-md bg-foreground/10 px-4 py-3 ${aside?.unseen ? "opacity-70" : ""}` : "gap-1.5"}
        >
          {aside && <AsideFacts aside={aside} />}
          {!prompt && <ReplyHeading id={id} />}
          {prompt ? <PromptText id={id} /> : <MessageText id={id} />}
          <MediaList items={media} />
          <DecisionChips decisions={decisions} />
        </Pressable>
      )}
    </RowActions>
  </>
})

const ThinkingRow = memo(function ThinkingRow({ id }: { id: string }) {
  const item = messageOf(useItem(id))
  const live = useStreaming(id)
  const since = useRef(Date.now())
  const [open, setOpen] = useState(false)
  if (item === undefined) return null
  const { title, body } = live ? liveReasoningSummary(item.text) : reasoningSummary(item.text)
  const header = thoughtHeader(title, live)
  const line = (
    <View className="min-w-0 flex-1 flex-row items-center gap-2">
      <ActivityIcon icon={icons.thinking} running={live} />
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">
        {header}
      </Text>
      {!live && item.durationMs !== undefined && <Text className="text-xs text-muted-foreground">{formatElapsed(item.durationMs)}</Text>}
      {live && <Clock since={since.current} prefix={TIME_SEPARATOR} testID="thought-clock" />}
    </View>
  )
  return (
    <RowActions target={{ kind: "item", key: id }} label={header}>
      {(actions) => (
        <View testID="thought">
          <Fold line={line} open={open} toggle={body === "" ? null : () => setOpen(!open)} onLongPress={actions}>
            <View className="mb-2 ml-2 border-l-2 border-border pl-3">
              <Markdown text={body} streaming={live} />
            </View>
          </Fold>
        </View>
      )}
    </RowActions>
  )
})

function settledMedia(call: ToolCallState): MediaItem[] {
  const output = call.structured?.output
  return [...(output ? outputMedia(output).filter((item) => !isInline(item)) : NO_MEDIA), ...documentMedia(call.structured?.documents)]
}

/** A call in its tier: a line that opens on request, or open from the time
 * the web draws it as a card or a window, as a write or a running shell, and
 * open from then on. The reader's choice outlives the row, which the list
 * draws again as it scrolls back. While a shell command's output box shows,
 * the box's status line tells its time and how it ended, and the line does not. */
export const ToolRow = memo(function ToolRow({ id }: { id: string }) {
  const item = useShownItem(id)
  const tool = item?.type === "tool" ? item : undefined
  const [open, setOpen] = useOpen(useFoldKey(id), tool !== undefined && tierOf(tool.call) !== "row")
  const openOutput = useOpenOutput(tool)
  const box = useOutputBox(tool !== undefined && boxesOutput(tool.call), tool?.call.execution ?? "unknown", tool?.id)
  if (tool === undefined) return null
  const header = headerOf(tool.call)
  const parts = open && box.held ? boxedHeader(header) : header
  const icon = toolIcons[toolEntry(tool.call.structured?.card?.family, tool.call.toolName).icon]
  return (
    <RowActions target={{ kind: "item", key: id }} label={rowName(parts)}>
      {(actions) => (
        <View testID="tool-row" className={open && !runsCalls(tool.call) ? "mb-1 gap-1 rounded-xl border border-border bg-muted/50 px-2 pb-2" : "gap-1"}>
          <Fold line={<ToolLine parts={parts} icon={icon} />} open={open} toggle={() => setOpen(!open)} onLongPress={actions} action={openOutput && <OpenOutputButton onPress={openOutput} />}>
            <ToolBody item={tool} box={box} qualifier={header.qualifier} />
            <OpenFileAction call={tool.call} />
          </Fold>
          <DecisionChips decisions={headerDecisions(tool)} />
          {tool.call.toolName === DELEGATING_TOOL && <Delegated callId={tool.id} input={tool.call.rawInput} />}
          <MediaList items={settledMedia(tool.call)} />
        </View>
      )}
    </RowActions>
  )
})

/** A run of reads, searches and commands as one line that opens to each
 * call, open while any of them or its turn runs, as the web's is. A run of
 * one is its call alone, drawn in the same place, so the call keeps its row,
 * and its output box, when a second joins and the line comes above it. */
const WorkGroupRow = memo(function WorkGroupRow({ row }: { row: GroupRow }) {
  const { ids } = row
  const foldKey = useFoldKey(row.key)
  const tools = useTools(ids)
  const summary = workSummary(tools)
  const running = useTranscript((transcript) => transcript.turns.byId[row.turn]?.state === "running")
  const [open, setOpen] = useOpen(foldKey, summary.open > 0 || running)
  const single = ids.length === 1
  const line = (
    <View className="min-w-0 flex-1 flex-row items-center gap-2">
      <ActivityIcon icon={icons.grouping} running={summary.open > 0} />
      <Text numberOfLines={2} className="min-w-0 flex-1 text-sm font-medium text-muted-foreground">
        {summary.text}
      </Text>
    </View>
  )
  return (
    <View testID={single ? undefined : "work-group"}>
      <Fold line={line} open={single || open} toggle={single ? null : () => setOpen(!open)} headless={single}>
        <View className={single ? undefined : "border-l border-border pl-1"}>
          {ids.map((id) => (
            <ToolRow key={id} id={id} />
          ))}
        </View>
      </Fold>
      {!single && !open && <DecisionChips warnings decisions={loudDecisions(tools)} />}
    </View>
  )
})

/** A run of quiet notices as one card with the rest stacked under it, as
 * the web's is, which opens to each. A run of one is that notice alone. */
const NoticeStackRow = memo(function NoticeStackRow({ row }: { row: NoticeGroupRow }) {
  const [open, setOpen] = useOpen(useFoldKey(row.key), false)
  if (row.ids.length === 1) return <EventRow id={row.ids[0]} />
  const layers = Math.min(row.ids.length - 1, MAX_STACK_LAYERS)
  const line = (
    <View className="min-w-0 shrink flex-row items-center gap-2">
      <Icon icon={icons.grouping} size="sm" className="text-muted-foreground" />
      <Text className="shrink text-sm font-medium text-muted-foreground">{`${row.ids.length} ${NOTICES_NOUN}`}</Text>
    </View>
  )
  return (
    <View testID="notice-group" className={open ? "min-w-0" : "max-w-full self-start"}>
      <View className={open ? undefined : "rounded-md border border-border bg-muted px-2"}>
        <Fold line={line} open={open} toggle={() => setOpen(!open)}>
          <View className="gap-1">
            {row.ids.map((id) => (
              <View key={id} className="min-w-0 rounded-md border border-border bg-muted/30 px-2">
                <EventRow id={id} />
              </View>
            ))}
          </View>
        </Fold>
      </View>
      {!open && (
        <View pointerEvents="none" testID="notice-stack-layers">
          <View className="mx-2 h-1 rounded-b-md border border-t-0 border-border bg-muted" />
          {layers > 1 && <View className="mx-4 h-1 rounded-b-md border border-t-0 border-border bg-muted opacity-60" />}
        </View>
      )}
    </View>
  )
})

function NoticeRow({ item }: { item: NoticeItem }) {
  const [open, setOpen] = useState(false)
  const color = NOTICE_COLORS[item.ended === "error" ? "error" : (item.tone ?? "info")]
  if (item.observation) {
    const { title, body } = observationParts(item.text)
    const line = (
      <NoticeLine item={item}>
        <Text testID="notice" numberOfLines={body && !open ? 2 : undefined} className={`text-sm ${color}`}>{title}</Text>
      </NoticeLine>
    )
    return (
      <>
        {body ? (
          <Fold line={<View className="min-w-0 flex-1">{line}</View>} open={open} toggle={() => setOpen(!open)}>
            <Text selectable className="border-t border-border py-2 text-sm text-muted-foreground">{body}</Text>
          </Fold>
        ) : <View className="py-2">{line}</View>}
        <DecisionChips decisions={item.decisions} />
      </>
    )
  }
  return (
    <NoticeLine item={item}>
      <View className="gap-1">
        <Text testID="notice" className={`text-sm ${color}`}>{item.text}</Text>
        <DecisionChips decisions={item.decisions} />
      </View>
    </NoticeLine>
  )
}

function askSubject(ask: Ask): string {
  if (ask.kind === "permission") return ask.toolCall.title || ASK_KINDS.permission
  if (ask.kind === "question") return ask.source?.message ?? ask.questions[0]?.question ?? ask.message
  return ask.message
}

function AskRow({ ask, settled, answer }: { ask: Ask; settled: boolean; answer?: string }) {
  const attend = useContext(AttendAsk)
  return (
    <View testID="inline-ask" className="flex-row items-center gap-2 rounded-md border border-border px-3 py-2">
      <Text className="text-sm font-medium text-foreground">{isSecretAsk(ask) ? SECRET_ASK : ASK_KINDS[ask.kind]}</Text>
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">
        {brief(askSubject(ask))}
      </Text>
      {settled ? (
        <Text className="text-sm text-muted-foreground">{answer ?? ASK_CLOSED}</Text>
      ) : (
        <Pressable accessibilityRole="button" onPress={() => attend(ask.requestId)} className="min-h-11 justify-center rounded-md border border-border px-3">
          <Text className="text-sm text-foreground">{ANSWER_ASK}</Text>
        </Pressable>
      )}
    </View>
  )
}

/** Work that runs beside the turn, as one compact row: its label, its state,
 * what it does now, and a tap that opens it. */
function StatusLine({ label, state, doing, icon, onPress, testID }: { label: string; state: string; doing?: string | null; icon: LucideIcon; onPress: () => void; testID: string }) {
  return (
    <Pressable testID={testID} accessibilityRole="button" onPress={onPress} className="min-h-11 flex-row items-center gap-2 rounded-md border border-border px-3 py-1 active:bg-accent">
      <Icon icon={icon} size="sm" className="text-muted-foreground" />
      <View className="min-w-0 flex-1">
        <Text numberOfLines={1} className="text-sm font-medium text-foreground">{label}</Text>
        {doing ? <Text numberOfLines={1} className="text-xs text-muted-foreground">{doing}</Text> : null}
      </View>
      <StatusPill label={state} />
      <Icon icon={icons.forward} size="sm" className="text-muted-foreground" />
    </Pressable>
  )
}

/** A standalone event too large to send, its details loaded from the
 * session it belongs to once the reader asks for them. */
function DeferredEventRow({ item }: { item: Extract<ChatItem, { type: "deferred-event" }> }) {
  const [expanded, setExpanded] = useState(false)
  const { event, eventId } = item.notification
  if (!("deferred" in event)) return null
  return (
    <View testID="deferred-event" className="gap-1">
      <Text className="text-xs text-muted-foreground">{EVENT_DETAILS}</Text>
      {expanded ? <DeferredBody id={eventId ?? ""} deferred={event} /> : <BodyButton label={LOAD_DETAILS} onPress={() => setExpanded(true)} />}
    </View>
  )
}

const EventRow = memo(function EventRow({ id }: { id: string }) {
  const item = useItem(id)
  const open = useContext(OpenSheet)
  switch (item?.type) {
    case "decision":
      return <DecisionChips decisions={item.decisions} />
    case "notice":
      return <NoticeRow item={item} />
    case "compaction":
      return (
        <View className="items-center gap-1">
          <Text className="text-center text-xs text-muted-foreground">{item.complete ? COMPACTED : COMPACTING}</Text>
          <DecisionChips decisions={item.decisions} />
        </View>
      )
    case "ask":
      return <AskRow ask={item.ask} settled={item.settled} answer={item.answer} />
    case "deferred-event":
      return <DeferredEventRow item={item} />
    case "task":
      return (
        <>
          <StatusLine
            testID="task-event-row"
            icon={icons.shell}
            label={item.task.command?.split("\n", 1)[0] ?? BACKGROUND_TASK}
            state={item.task.state ?? STATE_LABELS.running}
            onPress={() => open({ kind: "background", at: { kind: "task", taskId: item.task.taskId } })}
          />
          <DecisionChips decisions={item.decisions} />
        </>
      )
    default:
      return null
  }
})

export const TimelineItem = memo(function TimelineItem({ row }: { row: TimelineRow }) {
  switch (row.kind) {
    case "visual":
      return <MediaList items={[row.media]} />
    case "work-group":
      return <WorkGroupRow row={row} />
    case "notice-group":
      return <NoticeStackRow row={row} />
    case "prompt":
    case "reply":
      return <MessageRow id={row.id} prompt={row.kind === "prompt"} />
    case "thinking":
      return <ThinkingRow id={row.id} />
    case "tool":
      return <ToolRow id={row.id} />
    default:
      return <EventRow id={row.id} />
  }
})
