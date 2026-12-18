import { useContext, useMemo, useState, type ReactNode } from "react"
import { Text, View } from "react-native"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { restoreText, UNREVERT_FEATURE } from "@/acp/controls"
import { delegationKey } from "@/chat/children/session"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { CITE_LABEL, CITE_PROMPT, CITE_REPLY, CITED_OUT_OF_VIEW, QUOTE_ELSEWHERE } from "@/chat/cite-words"
import { closeOpenBlocks } from "@/chat/copy-markdown"
import type { CountFact } from "@/chat/count-facts"
import { messageDetails } from "@/chat/message-details"
import { REVIEW_PASSAGES } from "@/chat/review"
import { reviewSources } from "@/chat/review-sources"
import { OPEN_OUTPUT } from "@/chat/shell-view"
import {
  canFork,
  COPY_LABELS,
  DETAILS_TITLE,
  detailsLabel,
  EDIT_PROMPT,
  EDIT_PROMPT_TEXT,
  EDIT_PROMPT_TITLE,
  forkPoint,
  idle,
  NESTED_NOTE,
  OPEN_FULL_OUTPUT,
  OPEN_SUBAGENT,
  PROMPT_ACTION_LABELS,
  promptLabel,
  RESTORE_LABEL,
  REVERT_LABEL,
  revertText,
  revertTitle,
  rowActions,
  rowAnchor,
  rowTime,
  type RowAction,
  type RowItem,
} from "@/chat/row-actions"
import { useStreaming } from "@/chat/streaming"
import { callFile, copyValue, shownCommand, toolDetails, toolOutputText } from "@/chat/tools/model"
import type { NestedCall } from "@/chat/tools/nested"
import { ServicesContext, TranscriptContext, useItem } from "@/chat/transcript"
import { lastPrompt, PROMPT_KEY } from "@/chat/turns"
import type { ToolItem } from "@/chat/types"
import { CANCEL_LABEL, RESTORE_MODES } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { TRANSCRIPT_FEATURE, type Task } from "@/orchestration/model"
import { conversationOf } from "@/orchestration/target"
import { sendTo, type Candidate } from "@/sessions/send-to"
import { quoteSource } from "@/sessions/source"
import { controlsOf, sessionFeatures, StoreContext, useApp } from "@/store"
import type { RestoreMode } from "@/store/controls"
import { BottomSheet, Buttons, OptionRow, SaidLine, SheetButton, SheetTitle } from "~/asks/controls"
import { MediaScopeContext } from "~/chat/media"
import { RevealRow } from "~/chat/reveal-row"
import { useOpenOutput } from "~/chat/open-output"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { SessionChoices } from "~/intents/send-to"
import { chatHref } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { copyText } from "~/ui/clipboard"
import { icons } from "~/ui/icons"
import { OPEN_FILE } from "~/workbench/open-file-action"
import { openSessionFile } from "~/workbench/open-file"
import { outputFile } from "~/workbench/place"

export const COPY_MARKDOWN = "Copy as Markdown"
const SESSION_ACTIONS = ["edit", "retry", "forkBefore", "fork", "revert", "undo"] as const satisfies readonly RowAction[]
const ACTION_ICONS = { edit: icons.edit, retry: icons.retry, forkBefore: icons.fork, fork: icons.fork, revert: icons.revert, undo: icons.retry }
const SHEET_IDS = { user: "prompt-sheet", agent: "reply-sheet", thought: "thought-sheet", tool: "tool-sheet" } as const

/** The row a sheet acts on: an item of the transcript around it, or a call made inside another. */
export type RowTarget = { kind: "item"; key: string } | { kind: "nested"; call: NestedCall }

type Step = "menu" | "edit" | "revert" | "quote"
type SessionAction = (typeof SESSION_ACTIONS)[number]
type Copy = { label: string; text: string }

function sessionAction(action: RowAction): action is SessionAction {
  return (SESSION_ACTIONS as readonly RowAction[]).includes(action)
}

function itemCopies(item: RowItem): Copy[] {
  if (item.type === "message") return item.role === "agent" ? [{ label: COPY_LABELS.copy, text: item.text }, { label: COPY_MARKDOWN, text: closeOpenBlocks(item.text) }] : [{ label: COPY_LABELS.copy, text: item.text }]
  const command = item.call.toolName === "shell" ? shownCommand(item.call) : null
  return [
    { label: command !== null ? COPY_LABELS.copyCommand : COPY_LABELS.copyInput, text: copyValue(command ?? item.call.rawInput) },
    { label: COPY_LABELS.copyOutput, text: toolOutputText(item.call) },
  ]
}

function nestedCopies(call: NestedCall): Copy[] {
  const command = call.tool === "shell" && call.source
  return [
    { label: command ? COPY_LABELS.copyCommand : COPY_LABELS.copyInput, text: call.source?.code ?? copyValue(call.input) },
    { label: COPY_LABELS.copyOutput, text: copyValue(call.output ?? call.error) },
  ]
}

function CopyButtons({ copies, close }: { copies: readonly Copy[]; close: () => void }) {
  return copies.map(({ label, text }) => text !== "" && (
    <SheetButton key={label} icon={icons.copy} label={label} onPress={() => {
      close()
      void copyText(text)
    }} />
  ))
}

/** Facts under their names, then sentences. */
export function FactList({ facts, notes }: { facts: readonly CountFact[]; notes: readonly string[] }) {
  if (facts.length === 0 && notes.length === 0) return null
  return (
    <View testID="row-facts" className="gap-1">
      {facts.map(({ label, value }) => (
        <View key={label} className="flex-row gap-2">
          <Text className="text-sm text-muted-foreground">{label}</Text>
          <Text selectable className="min-w-0 flex-1 text-right text-sm text-foreground">{value}</Text>
        </View>
      ))}
      {notes.map((note) => <Text key={note} className="text-xs text-muted-foreground">{note}</Text>)}
    </View>
  )
}

function Sheet({ testID, label, onClose, footer, children }: { testID: string; label: string; onClose: () => void; footer?: ReactNode; children: ReactNode }) {
  return (
    <BottomSheet visible testID={testID} onClose={onClose} footer={footer} header={<>
      <SheetTitle>{DETAILS_TITLE}</SheetTitle>
      <Text numberOfLines={2} className="text-sm text-muted-foreground">{label}</Text>
    </>}>
      {children}
    </BottomSheet>
  )
}

/** The ways out of a call to what it touched: the output of the command it
 * runs, the child it started or the agent tasks its output lists, and the
 * file it names or shows in full. A
 * call in a child's conversation opens only the child its own session
 * started, never one the root's call of the same id did, as call ids are
 * unique only within a session. */
function ToolLinks({ item, close }: { item: ToolItem; close: () => void }) {
  const openSheet = useContext(OpenSheet)
  const scope = useContext(RowScopeContext)
  const media = useContext(MediaScopeContext)
  const store = useContext(StoreContext)
  const delegated = useApp((state) => {
    const session = scope && state.sessions[scope.sessionId]
    return session && item.call.toolName === DELEGATING_TOOL ? session.delegations[delegationKey(session.id, scope.callSessionId, item.id)] : undefined
  })
  const transcripts = useApp((state) => scope !== null && sessionFeatures(state, scope.sessionId).includes(TRANSCRIPT_FEATURE))
  const openOutput = useOpenOutput(item)
  const output = item.call.structured?.output
  const settled = output && !("deferred" in output) ? output : null
  const file = callFile(item.call)
  const shown = file === null && settled ? outputFile(settled) : null
  const listed = scope === null || delegated !== undefined || !settled || !("Tasks" in settled) ? [] : settled.Tasks
  const conversations = useApp(useShallow((state) => listed.map((entry) => conversationOf(entry, scope ? state.sessions[scope.sessionId] : undefined, transcripts))))
  const tasks = listed.flatMap((task, index) => {
    const conversation = conversations[index]
    return conversation === null ? [] : [{ conversation, task }]
  })
  const child = (subagentId: string, task?: Task) => () => {
    close()
    openSheet({ kind: "child", subagentId, task })
  }
  const openFile = (path: string, line?: number) => () => {
    close()
    if (media !== null && store !== null) void openSessionFile(store, media.session, path, line)
  }
  const files = media !== null && store !== null
  return <>
    {openOutput && <SheetButton testID="row-open-output" icon={icons.openOutput} label={OPEN_OUTPUT} onPress={() => {
      close()
      openOutput()
    }} />}
    {delegated !== undefined && <SheetButton icon={icons.subagent} label={OPEN_SUBAGENT} onPress={child(delegated)} />}
    {files && file !== null && <SheetButton icon={icons.external} label={OPEN_FILE} onPress={openFile(file)} />}
    {files && shown !== null && <SheetButton icon={icons.external} label={OPEN_FULL_OUTPUT} onPress={openFile(shown.path, shown.line)} />}
    {tasks.map(({ conversation, task }) => <SheetButton key={conversation} icon={icons.subagent} label={tasks.length > 1 ? `${OPEN_SUBAGENT} · ${task.label}` : OPEN_SUBAGENT} onPress={child(conversation, task)} />)}
  </>
}

function ItemSheet({ itemKey, label, onClose }: { itemKey: string; label: string; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const transcript = useContext(TranscriptContext)
  const open = useContext(OpenSheet)
  const scope = useContext(RowScopeContext)
  const item = useItem(itemKey)
  const live = useStreaming(itemKey)
  const row = item?.type === "message" || item?.type === "tool" ? item : null
  const services = useContext(ServicesContext)
  const side = services.sideThread === true
  const nested = scope === null || scope.nested || (row?.type === "tool" && row.call.subagentId !== null)
  const sessionId = side ? (services.sessionId ?? "") : nested ? "" : scope.sessionId
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => idle(state, sessionId))
  const prompt = row?.type === "message" && row.role === "user"
  const forkable = useApp((state) => canFork(state, sessionId, prompt))
  const last = useApp((state) => state.sessions[sessionId] !== undefined && lastPrompt(state.sessions[sessionId].turns) === itemKey)
  const pending = useApp((state) => controlsOf(state, sessionId).pendingRevert)
  const [step, setStep] = useState<Step>("menu")
  const [mode, setMode] = useState<RestoreMode>("both")
  const { said, pending: busy, run } = useControl()
  if (row === null) return null
  const actions = rowActions(row, { features, ready, canFork: forkable, last, nested, pending, side })
  const changes = actions.filter(sessionAction)
  const anchor = rowAnchor(row)
  const before = anchor !== null && "role" in anchor && anchor.role === "user"
  const canUndo = features.includes(UNREVERT_FEATURE)
  const details = row.type === "tool" ? toolDetails(row.call, row.id) : messageDetails(row, row.role === "thought" && !live ? row.durationMs : undefined)
  const time = rowTime(transcript.get(), row)
  const facts = time ? [...details.facts, time] : details.facts
  const notes = nested ? [...(details.notes ?? []), NESTED_NOTE] : (details.notes ?? [])

  const finish = (action: () => Promise<unknown>) => () =>
    void run(async () => {
      await action()
      onClose()
      return null
    })
  const fork = finish(async () => {
    const at = forkPoint(anchor, features)
    if (at !== null) await store.getState().forkSession(sessionId, at)
  })
  const revert = () =>
    void run(async () => {
      if (anchor === null) return null
      const { revert: revertTo, unrevert } = store.getState()
      const status = await revertTo(sessionId, anchor, mode)
      const text = restoreText(status)
      if (status !== "applied" && status !== "rewound") return text
      if (canUndo) nativeNotifier.undo(text, async () => nativeNotifier.message(await unrevert(sessionId)))
      else nativeNotifier.message(text)
      onClose()
      return null
    })
  const quoted = row.type === "message" ? { label: prompt ? CITE_PROMPT : CITE_REPLY, text: row.text, source: { kind: "selection" as const } } : null
  const review = () => {
    onClose()
    open({ kind: "review", sessionId, sources: reviewSources(row, sessionId) })
  }
  const cite = () => {
    if (quoted === null || !store.getState().addContext(sessionId, quoted)) return
    onClose()
    nativeNotifier.message(CITED_OUT_OF_VIEW)
  }
  const quoteIn = (to: Candidate) => {
    if (quoted === null) return
    const sent = sendTo(store.getState(), quoteSource(sessionId), to, () => ({ context: quoted }))
    if (!sent.sent) {
      if (sent.refused !== null) nativeNotifier.error(sent.refused)
      return
    }
    onClose()
    router.navigate(chatHref(to.node, to.id))
  }
  const press: Record<SessionAction, () => void> = {
    edit: () => setStep("edit"),
    retry: finish(() => store.getState().retryPrompt(sessionId)),
    forkBefore: fork,
    fork,
    revert: () => setStep("revert"),
    undo: () => void run(() => store.getState().unrevert(sessionId)),
  }

  return (
    <Sheet testID={SHEET_IDS[row.type === "tool" ? "tool" : row.role]} label={prompt ? promptLabel(row.text) : label} onClose={onClose}
      footer={step !== "menu" && <Buttons>
        <SheetButton label={CANCEL_LABEL} disabled={busy} onPress={() => setStep("menu")} />
        {step === "edit"
          ? <SheetButton testID="row-edit-submit" label={EDIT_PROMPT} tone="primary" disabled={busy || !ready} onPress={finish(() => store.getState().rewindPrompt(sessionId, itemKey.slice(PROMPT_KEY.length)))} />
          : step === "revert" && <SheetButton testID="row-revert-submit" label={REVERT_LABEL} tone="primary" disabled={busy || !ready} onPress={revert} />}
      </Buttons>}>
      {step === "menu" && <>
        <FactList facts={facts} notes={notes} />
        <View className="gap-2">
          <CopyButtons copies={itemCopies(row)} close={onClose} />
          {!nested && !side && <SheetButton testID="row-review" icon={icons.note} label={REVIEW_PASSAGES} disabled={busy} onPress={review} />}
          {actions.includes("cite") && <SheetButton testID="row-cite" icon={icons.note} label={CITE_LABEL} disabled={busy} onPress={cite} />}
          {actions.includes("cite") && <SheetButton testID="row-quote-elsewhere" icon={icons.quote} label={QUOTE_ELSEWHERE} disabled={busy} onPress={() => setStep("quote")} />}
          {row.type === "tool" && <ToolLinks item={row} close={onClose} />}
        </View>
        {changes.length > 0 && <View testID="row-changes" className="gap-2 border-t border-border pt-3">
          {changes.map((action) => (
            <SheetButton key={action} testID={`row-${action}`} icon={ACTION_ICONS[action]} label={PROMPT_ACTION_LABELS[action]} disabled={busy} onPress={press[action]} />
          ))}
        </View>}
      </>}
      {step === "quote" && <SessionChoices source={quoteSource(sessionId)} except={sessionId} testID="quote" busy={busy} pick={quoteIn} />}
      {step === "edit" && (
        <View testID="row-edit-confirm" className="gap-2">
          <Text className="text-base font-medium text-foreground">{EDIT_PROMPT_TITLE}</Text>
          <Text className="text-sm text-muted-foreground">{EDIT_PROMPT_TEXT}</Text>
        </View>
      )}
      {step === "revert" && (
        <View testID="row-revert-confirm" className="gap-2">
          <Text className="text-base font-medium text-foreground">{revertTitle(before)}</Text>
          <Text className="text-sm text-muted-foreground">{revertText(before, canUndo)}</Text>
          <View accessibilityRole="radiogroup" accessibilityLabel={RESTORE_LABEL} className="gap-1">
            {(Object.keys(RESTORE_MODES) as RestoreMode[]).map((choice) => (
              <OptionRow key={choice} label={RESTORE_MODES[choice]} picked={choice === mode} many={false} onPress={() => setMode(choice)} />
            ))}
          </View>
        </View>
      )}
      <SaidLine said={said} />
    </Sheet>
  )
}

function NestedSheet({ call, label, onClose }: { call: NestedCall; label: string; onClose: () => void }) {
  const { facts, notes = [] } = useMemo(() => toolDetails({ ...call, toolName: call.tool }), [call])
  return (
    <Sheet testID={SHEET_IDS.tool} label={label} onClose={onClose}>
      <FactList facts={facts} notes={notes} />
      <View className="gap-2">
        <CopyButtons copies={nestedCopies(call)} close={onClose} />
      </View>
    </Sheet>
  )
}

/** What a person can do with one row: what it says of itself and when it was
 * written, its copies, the ways to what it touched, and, in the main chat,
 * what the session can do from it now. A subagent's rows offer only their
 * copies and links, and a side answer's their copies and Cite, as the web's do. */
export function RowSheet({ target, label, onClose }: { target: RowTarget; label: string; onClose: () => void }) {
  return target.kind === "item" ? <ItemSheet itemKey={target.key} label={label} onClose={onClose} /> : <NestedSheet call={target.call} label={label} onClose={onClose} />
}

/** A row whose actions a long press, or the More button a short swipe shows,
 * opens in a sheet over whatever shows the row. `children` takes the way to
 * open it, for the long press of whatever the row presses. */
export function RowActions({ target, label, children }: { target: RowTarget; label: string; children: (open: () => void) => ReactNode }) {
  const [shown, setShown] = useState(false)
  const open = () => setShown(true)
  return <>
    <RevealRow label={detailsLabel(label)} onMore={open}>{children(open)}</RevealRow>
    {shown && <RowSheet target={target} label={label} onClose={() => setShown(false)} />}
  </>
}
