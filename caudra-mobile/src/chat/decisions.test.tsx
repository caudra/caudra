import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"

import type { BatchEntry, CodeCall, ToolOutput } from "@/acp/structured"
import { childCallId } from "@/chat/child-calls"
import { decisionsLabel, screeningTag } from "@/chat/decisions"
import { toolKey } from "@/chat/draft"
import { emptySession } from "@/chat/reducer"
import type { TimelineRow } from "@/chat/timeline"
import { decisionAnswer, keptWords, notKeptWords, runnerUpWords, type DecisionAnswer } from "@/chat/tools/decision-answers"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ChatItem, Decision, ToolItem } from "@/chat/types"
import { StoreContext } from "@/store"
import { DecisionChips } from "~/chat/decisions"
import { MessageList } from "~/chat/message-list"
import { TimelineItem } from "~/chat/rows"
import { RowServices } from "~/chat/services"
import { DecisionAnswerBody } from "~/chat/tools/decision-answer"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"

const CALL = "call-1"
const BATCH = "batch-1"
const SNIPPET = "code-1"
const SCORED = "0.79  peer-mail-screening.md  named"
const MISSED = "0.56  screening-failure-ux.md  below 0.75"
const PLAIN = "plain"
const PROMPT = promptItem("msg_01h455vb4pex5vsknk084sn02q", "Check the shell")
const BASE = { subject: CALL, feature: "shell", label: "shell_effect", chip: "may write" }
const LOUD: Decision = { ...BASE, state: "settled", tone: "loud", mode: "enforce", outcome: "acted", summary: "Shell can write", details: [SCORED, MISSED, PLAIN], screening: "flagged" }
const QUIET: Decision = { ...BASE, state: "quiet", chip: "no matches", details: [], took: 1200 }
const DONE_SHELL: BatchEntry = { tool: "shell", effect: "mutating", summary: "cargo build", status: "Success" }
const DONE_READ: BatchEntry = { tool: "file_read", effect: "read_only", summary: "src/lexer.rs", status: "Success" }
const DECIDE_INPUT: CodeCall["input"] = {
  input: { body: "crash at startup" },
  questions: [{ type: "score", name: "severity", instructions: "How severe is it?", levels: ["cosmetic", { label: "blocking", description: "no workaround" }] }, { type: "predicate", name: "bug" }],
}
const DECIDE_ANSWER = {
  model: "judge",
  answers: [
    { type: "score", name: "severity", score: 0.8, confidence: 0.9, probabilities: [{ label: "cosmetic", probability: 0.2 }, { label: "blocking", probability: 0.8 }] },
    { type: "predicate", name: "bug", probability: 0.55 },
  ],
}
const RERANK_INPUT: CodeCall["input"] = { query: "crashes", candidates: [{ name: "boot.rs", description: "startup" }, "panic.rs", "lib.rs"], threshold: 0.5 }
const RERANK_ANSWER = [{ index: 1, score: 0.9 }, { index: 0, score: 0.4 }]

jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
// Decision chips and folds don't depend on the colour of the snippet behind them.
jest.mock("@/headless/highlighted", () => ({ useHighlighted: () => null }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)

function settledCall(id: string, toolName: string, output: ToolOutput, decisions?: Decision[]): ToolItem {
  return {
    type: "tool", key: toolKey(id), id, early: null, decisions,
    call: { title: toolName, toolName, kind: "other", wire: { status: "completed", stage: null }, execution: "succeeded", provenance: "ordinary", content: [], rawInput: {}, rawOutput: undefined, subagentId: null, structured: { output } },
  }
}

function hostCall(helper: "decide" | "rerank", input: CodeCall["input"], answer: unknown): CodeCall {
  return { server: "decisions", tool: helper, helper, input, status: "success", output: { blocks: [{ kind: "text", text: JSON.stringify(answer) }] } }
}

async function renderRow(row: TimelineRow, items: readonly ChatItem[]) {
  const entities = Object.fromEntries(items.map((item) => [item.key, item]))
  await render(
    <StoreContext value={openStore(sessionWith(), [])}>
      <TranscriptContext value={fixedTranscript({ ...emptySession(SESSION, null), entities })}><TimelineItem row={row} /></TranscriptContext>
    </StoreContext>
  )
}

/** Opens every fold on screen, those inside the ones it opens too. */
async function openFolds() {
  let shut = screen.queryAllByTestId("fold").filter((fold) => fold.props.accessibilityState?.expanded === false)
  while (shut.length > 0) {
    await fireEvent.press(shut[0]!)
    shut = screen.queryAllByTestId("fold").filter((fold) => fold.props.accessibilityState?.expanded === false)
  }
}

const single = (item: ChatItem, kind: "tool" | "decision" = "decision"): TimelineRow => ({ kind, id: item.key, key: item.key, turn: "turn-0", size: kind, footer: null }) as TimelineRow

test("a call's decisions count into one chip that opens each decision's details with score bars", async () => {
  const item = settledCall(CALL, "file_read", { Plain: { text: "read" } }, [LOUD])
  await renderRow(single(item, "tool"), [item])
  expect(screen.getByText("1 decision")).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: decisionsLabel([LOUD]) }))
  const sheet = screen.getByTestId("decision-sheet")
  expect(within(sheet).getByText(LOUD.summary)).toBeOnTheScreen()
  expect(within(sheet).getByText(screeningTag("flagged"))).toBeOnTheScreen()
  expect(within(sheet).getAllByTestId("decision-score")).toHaveLength(2)
  expect(within(sheet).getByText("below 0.75")).toBeOnTheScreen()
  expect(within(sheet).getByText(PLAIN)).toBeOnTheScreen()
})

test("a session whose controls hide decisions shows neither chips nor decision rows", async () => {
  const call = settledCall(CALL, "file_read", { Plain: { text: "read" } }, [LOUD])
  const note: ChatItem = { type: "decision", key: "decision-1", decisions: [QUIET] }
  const base = sessionWith([PROMPT])
  const turn = { ...base.turns.byId["turn-0"]!, items: [call.key, note.key] }
  const session = { ...base, entities: { ...base.entities, [call.key]: call, [note.key]: note }, turns: { ...base.turns, byId: { [turn.id]: turn } } }
  const store = openStore(session, [], { showDecisions: false })
  await render(
    <StoreContext value={store}>
      <RowServices rootSessionId={SESSION} sessionId={SESSION}>
        <MessageList sessionId={SESSION} running={false} />
      </RowServices>
    </StoreContext>
  )
  expect(screen.getByTestId("tool-row")).toBeOnTheScreen()
  expect(screen.queryByTestId("decision-chips")).toBeNull()
  expect(screen.queryByTestId(`timeline-${note.key}`)).toBeNull()
})

test.each<[string, ChatItem]>([
  ["a standalone decision", { type: "decision", key: "decision-1", decisions: [QUIET] }],
  ["a notice", { type: "notice", key: "notice-1", text: "Turn stopped", decisions: [QUIET] }],
  ["a compaction", { type: "compaction", key: "compaction-1", complete: true, decisions: [QUIET] }],
  ["a background task", { type: "task", key: "task-1", task: { sessionId: SESSION, taskId: "task-1", command: "sleep 9" }, decisions: [QUIET] }],
])("%s shows the decisions taken about it", async (_case, item) => {
  await renderRow(single(item), [item])
  expect(screen.getByRole("button", { name: decisionsLabel([QUIET]) })).toBeOnTheScreen()
  expect(screen.getByText("checked")).toBeOnTheScreen()
})

test("a batch shows each decision on the call it is about, never on its header", async () => {
  const item = settledCall(BATCH, "batch", { Batch: { entries: [DONE_SHELL, DONE_READ], text: "" } }, [{ ...QUIET, subject: BATCH }, { ...LOUD, subject: childCallId(BATCH, 1) }])
  await renderRow(single(item, "tool"), [item])
  expect(screen.getByText("checked")).toBeOnTheScreen()
  await openFolds()
  const [first, second] = screen.getAllByTestId("nested-call")
  expect(within(first!).queryByTestId("decision-chips")).toBeNull()
  expect(within(second!).getByText("1 decision")).toBeOnTheScreen()
})

test("a decision about a call two batches deep shows on that call alone", async () => {
  const outer = "batch-2"
  const inner: BatchEntry = { tool: "batch", effect: "read_only", summary: "two reads", status: "Success", output: { Batch: { entries: [DONE_READ, DONE_READ], text: "" } } }
  const item = settledCall(outer, "batch", { Batch: { entries: [inner, DONE_SHELL], text: "" } }, [{ ...LOUD, subject: childCallId(childCallId(outer, 0), 1) }])
  await renderRow(single(item, "tool"), [item])
  await openFolds()
  const [, sibling, grandchild, uncle] = screen.getAllByTestId("nested-call")
  expect(screen.getAllByTestId("decision-chips")).toHaveLength(1)
  expect(within(grandchild!).getByTestId("decision-chips")).toBeOnTheScreen()
  expect(within(sibling!).queryByTestId("decision-chips")).toBeNull()
  expect(within(uncle!).queryByTestId("decision-chips")).toBeNull()
})

test("a decision about a snippet's host call shows on that call", async () => {
  const snippet = "code-2"
  const calls = [hostCall("decide", DECIDE_INPUT, DECIDE_ANSWER), hostCall("rerank", RERANK_INPUT, RERANK_ANSWER)]
  const item = settledCall(snippet, "code", { Code: { code: "await decisions.rerank()", calls, outcome: { status: "completed" } } }, [{ ...LOUD, subject: childCallId(snippet, 1) }])
  await renderRow(single(item, "tool"), [item])
  await openFolds()
  const [first, second] = screen.getAllByTestId("nested-call")
  expect(screen.getAllByTestId("decision-chips")).toHaveLength(1)
  expect(within(first!).queryByTestId("decision-chips")).toBeNull()
  expect(within(second!).getByTestId("decision-chips")).toBeOnTheScreen()
})

test("a folded run of calls warns of the loud decisions inside it", async () => {
  const loud = settledCall(CALL, "file_read", { Plain: { text: "read" } }, [LOUD])
  const calm = settledCall("call-2", "file_read", { Plain: { text: "read" } }, [QUIET])
  await renderRow({ kind: "work-group", key: "group-1", turn: "turn-0", size: "tool", footer: null, ids: [loud.key, calm.key] }, [loud, calm])
  expect(screen.getByText("1 warning")).toBeOnTheScreen()
  expect(screen.queryByText("checked")).toBeNull()
})

test("a snippet's decide and rerank calls open to their verdicts and ranking", async () => {
  const calls = [hostCall("decide", DECIDE_INPUT, DECIDE_ANSWER), hostCall("rerank", RERANK_INPUT, RERANK_ANSWER)]
  const item = settledCall(SNIPPET, "code", { Code: { code: "await decisions.decide()", calls, outcome: { status: "completed" } } })
  await renderRow(single(item, "tool"), [item])
  await openFolds()
  const [decide, rerank] = screen.getAllByTestId("decision-answer")
  expect(within(decide!).getByText("How severe is it?")).toBeOnTheScreen()
  expect(within(decide!).getByText("no workaround")).toBeOnTheScreen()
  const read = decisionAnswer(calls[0]!) as Extract<DecisionAnswer, { helper: "decide" }>
  expect(within(decide!).getByText(runnerUpWords(read.verdicts[1]!)!)).toBeOnTheScreen()
  expect(within(rerank!).getByText(keptWords(2, 3), { exact: false })).toBeOnTheScreen()
  expect(within(rerank!).getByText(notKeptWords(1))).toBeOnTheScreen()
})

test("a rerank answer lists what it kept, best first", async () => {
  await render(<DecisionAnswerBody answer={decisionAnswer(hostCall("rerank", RERANK_INPUT, RERANK_ANSWER))!} />)
  expect(screen.getByText("panic.rs")).toBeOnTheScreen()
  expect(screen.getByText(" startup")).toBeOnTheScreen()
  expect(screen.getByText("1")).toBeOnTheScreen()
  expect(screen.getByText("2")).toBeOnTheScreen()
})

test("chips alone follow the decisions they are given", async () => {
  await render(<DecisionChips decisions={[QUIET, { ...QUIET, took: 100 }]} />)
  expect(screen.getByText("checked")).toBeOnTheScreen()
  expect(screen.getByText("1.2s")).toBeOnTheScreen()
})
