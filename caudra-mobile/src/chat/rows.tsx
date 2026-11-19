import type { LucideIcon } from "lucide-react-native"
import { createContext, memo, useContext, useState, type ReactNode } from "react"
import { ActivityIndicator, Pressable, ScrollView, Text, View } from "react-native"

import { brief } from "@/chat/budget"
import { delegatedAt } from "@/chat/children/session"
import { childAsking, childStanding, DELEGATING_TOOL } from "@/chat/children/standing"
import { CHILD_STATES, conversationLabel, OPEN_CONVERSATION } from "@/chat/children/words"
import { closeOpenBlocks } from "@/chat/copy-markdown"
import { formatElapsed } from "@/chat/clock"
import { observationParts } from "@/chat/observation"
import { liveReasoningSummary, reasoningSummary, thoughtHeader } from "@/chat/reasoning-summary"
import { useStreaming } from "@/chat/streaming"
import type { TimelineRow } from "@/chat/timeline"
import { headerOf, rowName, STATE_LABELS, type HeaderParts } from "@/chat/tools/model"
import { toolEntry } from "@/chat/tools/registry"
import { workSummary } from "@/chat/tools/summary"
import { TranscriptContext, useItem, useMessageText, useShownItem, useTools, useTranscript } from "@/chat/transcript"
import type { Ask, ChatItem, Execution, NoticeItem, RequestId, ToolCallState } from "@/chat/types"
import { useClippedText } from "@/headless/clipped"
import { taskWaiting, useApp } from "@/store"
import { mediaKey, outputMedia, type MediaItem } from "@/media/model"
import { Markdown } from "~/markdown/markdown"
import { MONO } from "~/markdown/fonts"
import { MediaView } from "~/chat/media"
import { toolBodyText } from "@/chat/tools/text"
import { PROMPT_ACTIONS } from "~/chat/prompt-sheet"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { BottomSheet, SheetButton } from "~/asks/controls"
import { COPY, copyText } from "~/ui/clipboard"
import { Icon } from "~/ui/icon"
import { icons, toolIcons } from "~/ui/icons"
import { OpenFileAction } from "~/workbench/open-file-action"

const STATE_GLYPHS: Record<Exclude<Execution, "running" | "cancelling">, string> = {
  drafting: "◌",
  queued: "○",
  awaitingApproval: "✋",
  succeeded: "✓",
  failed: "✕",
  cancelled: "■",
  unknown: "?",
}
const PROBLEM_GLYPH = "⚠"
const NOTICE_COLORS = {
  info: "text-muted-foreground", warning: "text-amber-700 dark:text-amber-400", error: "text-destructive",
  success: "text-emerald-700 dark:text-emerald-400", autopilot: "text-primary",
}
const ABANDONED_GLYPH = "–"
const OPEN_MARK = "▾"
const CLOSED_MARK = "▸"
const TONE_CLASSES: Record<NonNullable<HeaderParts["tone"]>, string> = {
  failed: "text-destructive",
  warning: "text-muted-foreground",
  attention: "text-primary",
}
const ASK_KINDS: Record<Ask["kind"], string> = { permission: "Permission", form: "Question", question: "Question" }
const ANSWER_ASK = "Answer"
const ASK_CLOSED = "Closed"
const COMPACTING = "Compacting context…"
const COMPACTED = "Context compacted"
const BACKGROUND_TASK = "Background task"
const NO_OUTPUT = "No output"
const TIME_SEPARATOR = " · "
const NO_MEDIA: MediaItem[] = []
const REPLY_ACTIONS = "Reply actions"
const COPY_MARKDOWN = "Copy as Markdown"

/** Opens the sheet that answers the ask `requestId`. */
export const AttendAsk = createContext<(requestId: RequestId) => void>(() => undefined)

function messageOf(item: ChatItem | undefined) {
  return item?.type === "message" ? item : undefined
}

const MessageText = memo(function MessageText({ id }: { id: string }) {
  return <Markdown text={useMessageText(id)} streaming={useStreaming(id)} />
})

function MediaList({ items }: { items: readonly MediaItem[] }) {
  return items.map((item) => <MediaView key={mediaKey(item)} item={item} />)
}

function ReplyRow({ id, children }: { id: string; children: ReactNode }) {
  const transcript = useContext(TranscriptContext)
  const [reply, setReply] = useState<string | null>(null)
  const close = () => setReply(null)
  const open = () => setReply(messageOf(transcript.get().entities[id])?.text || null)
  const copy = (text: string) => {
    close()
    void copyText(text)
  }
  return <>
    <Pressable testID="agent-message" accessible={false} accessibilityHint={REPLY_ACTIONS} onLongPress={open} className="gap-2">{children}</Pressable>
    {reply !== null && (
      <BottomSheet visible testID="reply-sheet" onClose={close}>
        <Text accessibilityRole="header" className="text-base font-semibold text-foreground">{REPLY_ACTIONS}</Text>
        <SheetButton icon={icons.copy} label={COPY} onPress={() => copy(reply)} />
        <SheetButton icon={icons.copy} label={COPY_MARKDOWN} onPress={() => copy(closeOpenBlocks(reply))} />
      </BottomSheet>
    )}
  </>
}

const MessageRow = memo(function MessageRow({ id, prompt }: { id: string; prompt: boolean }) {
  const media = useTranscript((transcript) => messageOf(transcript.entities[id])?.media) ?? NO_MEDIA
  const open = useContext(OpenSheet)
  const scope = useContext(RowScopeContext)
  const body = (
    <>
      <MessageText id={id} />
      <MediaList items={media} />
    </>
  )
  if (!prompt) return <ReplyRow key={id} id={id}>{body}</ReplyRow>
  return (
    <Pressable
      testID="user-message"
      disabled={scope === null || scope.nested}
      accessibilityHint={PROMPT_ACTIONS}
      onLongPress={() => open({ kind: "prompt", key: id })}
      className="max-w-[90%] gap-2 self-end rounded-2xl bg-muted px-3 py-2"
    >
      {body}
    </Pressable>
  )
})

/** A line that opens to more on a tap. */
function Fold({ line, open, toggle, children }: { line: ReactNode; open: boolean; toggle: (() => void) | null; children?: ReactNode }) {
  return (
    <View className="gap-1">
      <Pressable disabled={toggle === null} onPress={toggle ?? undefined} className="min-h-8 flex-row items-center gap-2">
        <Text className="w-3 text-xs text-muted-foreground">{toggle === null ? "" : open ? OPEN_MARK : CLOSED_MARK}</Text>
        {line}
      </Pressable>
      {open && children}
    </View>
  )
}

const ThinkingRow = memo(function ThinkingRow({ id }: { id: string }) {
  const item = messageOf(useItem(id))
  const live = useStreaming(id)
  const [open, setOpen] = useState(false)
  if (item === undefined) return null
  const { title, body } = live ? liveReasoningSummary(item.text) : reasoningSummary(item.text)
  const time = !live && item.durationMs !== undefined ? `${TIME_SEPARATOR}${formatElapsed(item.durationMs)}` : ""
  const line = (
    <View className="min-w-0 flex-1 flex-row items-center gap-2">
      {live && <ActivityIndicator size="small" />}
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">
        {thoughtHeader(title, live)}
        {time}
      </Text>
    </View>
  )
  return (
    <View testID="thought">
      <Fold line={line} open={open} toggle={body === "" ? null : () => setOpen(!open)}>
        <View className="pl-5 opacity-75">
          <Markdown text={body} streaming={live} />
        </View>
      </Fold>
    </View>
  )
})

function StateMark({ parts }: { parts: HeaderParts }) {
  if (parts.execution === "running" || parts.execution === "cancelling") return <ActivityIndicator size="small" />
  const glyph = parts.abandoned ? ABANDONED_GLYPH : parts.problem !== null ? PROBLEM_GLYPH : STATE_GLYPHS[parts.execution]
  return <Text className={`w-4 text-center text-sm ${parts.tone === null ? "text-muted-foreground" : TONE_CLASSES[parts.tone]}`}>{glyph}</Text>
}

function ToolLine({ parts, icon }: { parts: HeaderParts; icon: LucideIcon }) {
  return (
    <View accessibilityLabel={`${rowName(parts)}, ${parts.state}`} className="min-w-0 flex-1 flex-row items-center gap-2">
      <StateMark parts={parts} />
      <Icon icon={icon} size="sm" className="text-muted-foreground" />
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-foreground">
        <Text className="font-medium">{parts.verb}</Text>
        {parts.target !== "" && (
          <Text style={parts.literal ? MONO : undefined} className="text-muted-foreground">
            {` ${parts.target}`}
          </Text>
        )}
      </Text>
      {parts.qualifier !== null && parts.qualifier !== parts.state && (
        <Text numberOfLines={1} className={`max-w-32 text-xs ${parts.tone === null ? "text-muted-foreground" : TONE_CLASSES[parts.tone]}`}>
          {parts.qualifier}
        </Text>
      )}
    </View>
  )
}

/** What an opened call shows, a page at a time, read whole so its live tail follows. */
function ToolBody({ id }: { id: string }) {
  const item = useItem(id)
  const { shown, more, showMore } = useClippedText(item?.type === "tool" ? toolBodyText(item.call) : "")
  if (item?.type !== "tool") return null
  return (
    <View className="ml-5 gap-1">
      <ScrollView horizontal className="rounded-md bg-muted" contentContainerClassName="p-2">
        <Text selectable style={MONO} className="text-xs text-foreground">
          {shown === "" ? NO_OUTPUT : shown}
        </Text>
      </ScrollView>
      {more !== null && (
        <Pressable testID="tool-show-more" onPress={showMore} className="min-h-8 justify-center">
          <Text className="text-xs text-primary">{more}</Text>
        </Pressable>
      )}
    </View>
  )
}

function settledMedia(call: ToolCallState): MediaItem[] {
  const output = call.structured?.output
  return output === undefined || "deferred" in output ? NO_MEDIA : outputMedia(output)
}

/** The child a delegating call started: how it stands, and the way into its conversation. */
function Delegated({ callId, sessionId, callSessionId }: { callId: string; sessionId: string; callSessionId: string }) {
  const open = useContext(OpenSheet)
  const childId = useApp((state) => {
    const session = state.sessions[sessionId]
    return session === undefined ? undefined : delegatedAt(session, callSessionId, callId)
  })
  const subagent = useApp((state) => state.sessions[sessionId]?.subagents.find((row) => row.id === childId))
  const asking = useApp((state) => childId !== undefined && childAsking(state.sessions[sessionId], childId))
  const waiting = useApp((state) => (childId === undefined ? null : taskWaiting(state, sessionId, childId)))
  if (childId === undefined) return null
  const standing = childStanding(subagent, asking, waiting)
  const label = subagent?.label || childId
  return (
    <Pressable
      testID="open-child"
      accessibilityRole="button"
      accessibilityLabel={conversationLabel(label)}
      accessibilityHint={OPEN_CONVERSATION}
      onPress={() => open({ kind: "child", subagentId: childId })}
      className="ml-5 min-h-11 flex-row items-center gap-2 rounded-md border border-border px-3"
    >
      <Icon icon={icons.subagent} size="sm" className="text-muted-foreground" />
      <Text testID="child-standing" numberOfLines={1} className={`min-w-0 flex-1 text-sm ${standing.tone === null ? "text-muted-foreground" : TONE_CLASSES[standing.tone]}`}>
        {standing.word}
      </Text>
      <Text className="text-sm text-primary">{OPEN_CONVERSATION}</Text>
      <Icon icon={icons.forward} size="sm" className="text-primary" />
    </Pressable>
  )
}

const ToolRow = memo(function ToolRow({ id }: { id: string }) {
  const item = useShownItem(id)
  const scope = useContext(RowScopeContext)
  const [open, setOpen] = useState(false)
  if (item?.type !== "tool") return null
  const parts = headerOf(item.call)
  const icon = toolIcons[toolEntry(item.call.structured?.card?.family, item.call.toolName).icon]
  return (
    <View testID="tool-row" className="gap-2">
      <Fold line={<ToolLine parts={parts} icon={icon} />} open={open} toggle={() => setOpen(!open)}>
        <ToolBody id={id} />
        <OpenFileAction call={item.call} />
      </Fold>
      {scope !== null && item.call.toolName === DELEGATING_TOOL && <Delegated callId={item.id} sessionId={scope.sessionId} callSessionId={scope.callSessionId} />}
      <MediaList items={settledMedia(item.call)} />
    </View>
  )
})

/** A run of reads and searches as one line that opens to each call. */
const WorkGroupRow = memo(function WorkGroupRow({ ids }: { ids: readonly string[] }) {
  const tools = useTools(ids)
  const [open, setOpen] = useState(false)
  const summary = workSummary(tools)
  const line = (
    <View className="min-w-0 flex-1 flex-row items-center gap-2">
      {summary.open > 0 && <ActivityIndicator size="small" />}
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">
        {summary.text}
      </Text>
    </View>
  )
  return (
    <View testID="work-group">
      <Fold line={line} open={open} toggle={() => setOpen(!open)}>
        <View className="gap-1 pl-4">
          {ids.map((id) => (
            <ToolRow key={id} id={id} />
          ))}
        </View>
      </Fold>
    </View>
  )
})

function NoticeRow({ item }: { item: NoticeItem }) {
  const [open, setOpen] = useState(false)
  const color = NOTICE_COLORS[item.ended === "error" ? "error" : (item.tone ?? "info")]
  if (item.observation) {
    const { title, body } = observationParts(item.text)
    const line = <Text testID="notice" className={`min-w-0 flex-1 text-sm ${color}`}>{title}</Text>
    return body ? (
      <Fold line={line} open={open} toggle={() => setOpen(!open)}>
        <Text selectable className="pl-5 text-sm text-muted-foreground">{body}</Text>
      </Fold>
    ) : line
  }
  return (
    <Text testID="notice" className={`text-sm ${color}`}>
      {item.text}
    </Text>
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
      <Text className="text-sm font-medium text-foreground">{ASK_KINDS[ask.kind]}</Text>
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">
        {brief(askSubject(ask))}
      </Text>
      {settled ? (
        <Text className="text-sm text-muted-foreground">{answer ?? ASK_CLOSED}</Text>
      ) : (
        <Pressable onPress={() => attend(ask.requestId)} className="min-h-11 justify-center rounded-md border border-border px-3">
          <Text className="text-sm text-foreground">{ANSWER_ASK}</Text>
        </Pressable>
      )}
    </View>
  )
}

function StatusLine({ label, state, icon, onPress, testID }: { label: string; state: string; icon: LucideIcon; onPress: () => void; testID: string }) {
  return (
    <Pressable testID={testID} accessibilityRole="button" onPress={onPress} className="min-h-8 flex-row items-center gap-2">
      <Icon icon={icon} size="sm" className="text-muted-foreground" />
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted-foreground">
        <Text className="font-medium text-foreground">{label}</Text>
        {`${TIME_SEPARATOR}${state}`}
      </Text>
    </Pressable>
  )
}

const EventRow = memo(function EventRow({ id }: { id: string }) {
  const item = useItem(id)
  const open = useContext(OpenSheet)
  switch (item?.type) {
    case "notice":
      return <NoticeRow item={item} />
    case "compaction":
      return <Text className="text-center text-xs text-muted-foreground">{item.complete ? COMPACTED : COMPACTING}</Text>
    case "ask":
      return <AskRow ask={item.ask} settled={item.settled} answer={item.answer} />
    case "subagent":
      return (
        <StatusLine
          testID="subagent-row"
          icon={icons.subagent}
          label={item.subagent.label}
          state={item.subagent.activity ?? CHILD_STATES[item.subagent.state]}
          onPress={() => open({ kind: "child", subagentId: item.subagent.id })}
        />
      )
    case "task":
      return (
        <StatusLine
          testID="task-event-row"
          icon={icons.shell}
          label={item.task.command?.split("\n", 1)[0] ?? BACKGROUND_TASK}
          state={item.task.state ?? STATE_LABELS.running}
          onPress={() => open({ kind: "background" })}
        />
      )
    default:
      return null
  }
})

export const TimelineItem = memo(function TimelineItem({ row }: { row: TimelineRow }) {
  switch (row.kind) {
    case "work-group":
      return <WorkGroupRow ids={row.ids} />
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
