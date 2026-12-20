import { expect, test } from "bun:test"
import { toast } from "sonner"

import {
  CANCEL_FEATURE,
  CANCEL_IDLE_TEXT,
  CANCEL_STALE_TEXT,
  COMPACT_FEATURE,
  COMPACT_PROMPT,
  NATIVE_QUESTION,
  QUESTION_RESOLVED,
  QUEUE_CHANGED,
  QUEUE_CONTENT_FEATURE,
  QUEUE_EDITING_TEXT,
  QUEUE_GET,
  QUEUE_LANES_FEATURE,
  QUEUE_LIST,
  QUEUE_PLACE_FEATURE,
  QUEUE_REFUSAL_TEXTS,
  QUEUE_STALE_TEXT,
  SESSION_BOUNDARY,
  SESSION_CANCEL,
  questionReply,
  type OwnerQueue,
  type OwnerQueueItem,
} from "@/acp/controls"
import { MOVE_CHAIN_LIMIT, type QueueMove } from "@/composer/lanes"
import { ASSISTANT_LABEL, type ReviewNote } from "@/chat/review"
import { pasteLabel } from "@/composer/pastes"
import { controlsOf, NO_CONTROLS, noticeOf, sessionFeatures, shownQueue, type QueueNotice } from "@/store"
import { ADDED_TO_STASH } from "@/store/composer"
import { adoptedListing, FEATURES, listing, notices, opened, OwnerAgent, PHONE, REVISION, SESSION, placing, until } from "#web/test/owner-agent"

const RUN = 7
const NEXT_RUN = 8
const QUEUE_MOVE = "_caudra/queue/move"
const QUEUE_PLACE = "_caudra/queue/place"
const QUEUE_EDIT = "_caudra/queue/edit"
const QUEUE_REMOVE = "_caudra/queue/remove"
const CONNECTION_LOST = -32000
const CONNECTION_LOST_TEXT = "The connection to the owner closed."
const QUEUED_TEXT = "then rename baz"
const EDITED_TEXT = "then rename qux"
const PASTED_LOG = "error: first\nerror: second\nerror: third"
const TAKEN_OVER_ID = 9
const EDITING_FEATURES = [...FEATURES, QUEUE_PLACE_FEATURE, QUEUE_CONTENT_FEATURE]
const PLACE_FIRST: QueueMove = { kind: "place", id: 2, before: 1 }
const QUESTION_ID = "q-1"
const ASKED = 41
const PLAIN_CANCEL = "session/cancel"
const HALF_WRITTEN = "half written"
const CITED = "cited.ts"
const MOVED_TO = "/projects/main"
const CANCEL_REQUEST = "$/cancel_request"
const ANSWERED_IN_TUI = "Question answered in the TUI."
const CLOSED_UNANSWERED = "Question closed without an answer."
const CANCELLATION_REPORTS_THE_OWNER_RECEIPT_AS_SUCCESS = {
  stale: { status: "stale", currentRunId: NEXT_RUN },
  idle: { status: "idle" },
}

test("a session's own controls stand in for what its server lists", async () => {
  const [store] = await opened()

  expect(sessionFeatures(store.getState(), SESSION)).toEqual(FEATURES)
})

test("an owner's queue changes only forward", async () => {
  const [store, agent] = await opened()

  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...adoptedListing(REVISION + 1) } })
  await until(() => controlsOf(store.getState(), SESSION).queue?.revision === REVISION + 1)
  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...adoptedListing(REVISION) } })
  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...adoptedListing(REVISION + 2), items: [] } })
  await until(() => controlsOf(store.getState(), SESSION).queue?.revision === REVISION + 2)

  expect(controlsOf(store.getState(), SESSION).queue?.items).toEqual([])
})

test.each([
  ["stale twice", { status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 }, QUEUE_STALE_TEXT, [REVISION, REVISION + 1]],
  ["beingEdited", { status: "notApplied", reason: "beingEdited", id: 1 }, QUEUE_EDITING_TEXT, [REVISION]],
])("a queue change the owner answers %s shows the latest and says why", async (_, outcome, text, sent) => {
  const [store, agent] = await opened()
  await store.getState().refreshQueue(SESSION)
  agent.answers[QUEUE_MOVE] = { outcome, queue: adoptedListing(REVISION + 1) }

  const applied = await store.getState().changeOwnerQueue(SESSION, { kind: "move", id: 1, up: true })

  expect(applied).toBe(false)
  expect(agent.requests(QUEUE_MOVE).map((params) => params.expectedRevision)).toEqual(sent)
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queue: { revision: REVISION + 1 }, queueNotice: noticeOf(text) })
})

test.each([
  ["still waits is sent again and applies", adoptedListing(REVISION + 1), [REVISION, REVISION + 1], null],
  ["has gone is not sent again", { ...adoptedListing(REVISION + 1), items: [] }, [REVISION], QUEUE_STALE_TEXT],
])("a delete answered stale while the entry %s", async (_, latest, sent, notice) => {
  const [store, agent] = await opened()
  await store.getState().refreshQueue(SESSION)
  agent.answers[QUEUE_REMOVE] = (params: { expectedRevision: number }) =>
    params.expectedRevision === REVISION
      ? { outcome: { status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 }, queue: latest }
      : { outcome: { status: "applied" }, queue: { ...latest, revision: REVISION + 2, items: [] } }

  await store.getState().changeOwnerQueue(SESSION, { kind: "remove", id: 1 })

  expect(agent.requests(QUEUE_REMOVE).map((params) => params.expectedRevision)).toEqual(sent)
  expect(controlsOf(store.getState(), SESSION).queueNotice).toEqual(noticeOf(notice))
})

function entry(id: number, summary: string, lane: OwnerQueueItem["lane"] = "queue"): OwnerQueueItem {
  return { id, messageId: `m${id}`, lane, controller: null, summary, editing: false }
}

function twoWaiting(revision: number, items = [entry(1, "first"), entry(2, "second")]): OwnerQueue {
  return { revision, delivery: "separate", items }
}

async function queued(features = EDITING_FEATURES, listed = twoWaiting(REVISION)) {
  const agent = listing(features)
  agent.answers[QUEUE_LIST] = listed
  const [store] = await opened(agent)
  await store.getState().refreshQueue(SESSION)
  return [store, agent] as const
}

const ids = (queue: OwnerQueue | null) => queue?.items.map((item) => item.id)

const PLACE_LAST: QueueMove = { kind: "place", id: 1, before: null }

const THREE_WAITING = twoWaiting(REVISION, [entry(1, "first"), entry(2, "second"), entry(3, "third")])

test("a drag made while another waits for its answer lands after it", async () => {
  const [store, agent] = await queued(EDITING_FEATURES, THREE_WAITING)
  placing(agent, THREE_WAITING)

  const answered = await Promise.all([
    store.getState().moveQueued(SESSION, { kind: "place", id: 3, before: 1 }),
    store.getState().moveQueued(SESSION, PLACE_LAST),
  ])

  expect(answered).toEqual([true, true])
  expect(agent.requests(QUEUE_PLACE)).toEqual([
    { sessionId: SESSION, expectedRevision: REVISION, id: 3, before: 1 },
    { sessionId: SESSION, expectedRevision: REVISION + 1, id: 1, before: null },
  ])
  expect(ids(controlsOf(store.getState(), SESSION).queue)).toEqual([3, 2, 1])
})

test("a move the owner refuses between two others says why, and the one after it still applies", async () => {
  const [store, agent] = await queued(EDITING_FEATURES, THREE_WAITING)
  placing(agent, THREE_WAITING, (params) => params.id === 2)

  const answered = await Promise.all([
    store.getState().moveQueued(SESSION, { kind: "place", id: 3, before: 1 }),
    store.getState().moveQueued(SESSION, { kind: "place", id: 2, before: 3 }),
    store.getState().moveQueued(SESSION, PLACE_LAST),
  ])

  expect(answered).toEqual([true, false, true])
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queueMoves: [], queueNotice: noticeOf(QUEUE_REFUSAL_TEXTS.crossesCompact) })
  expect(ids(controlsOf(store.getState(), SESSION).queue)).toEqual([3, 2, 1])
})

test("the shown order never falls back to the listing between answers", async () => {
  const [store, agent] = await queued(EDITING_FEATURES, THREE_WAITING)
  placing(agent, THREE_WAITING)
  const shown: (number[] | undefined)[] = []
  const unsubscribe = store.subscribe((state) => void shown.push(ids(shownQueue(controlsOf(state, SESSION)))))

  await Promise.all([
    store.getState().moveQueued(SESSION, { kind: "place", id: 3, before: 1 }),
    store.getState().moveQueued(SESSION, PLACE_LAST),
  ])
  unsubscribe()

  const changes = shown.filter((order, at) => at === 0 || JSON.stringify(order) !== JSON.stringify(shown[at - 1]))
  expect(changes).toEqual([[3, 1, 2], [3, 2, 1]])
})

test("moves past the chain's limit are not taken", async () => {
  const [store] = await queued()

  const moves = Array.from({ length: MOVE_CHAIN_LIMIT + 1 }, () => store.getState().moveQueued(SESSION, PLACE_FIRST))
  const taken = controlsOf(store.getState(), SESSION).queueMoves.length

  expect([taken, await moves.at(-1)]).toEqual([MOVE_CHAIN_LIMIT, false])
})

test("a move shows at once over the listing it was made against", async () => {
  const [store] = await queued()

  void store.getState().moveQueued(SESSION, PLACE_FIRST)

  expect(ids(shownQueue(controlsOf(store.getState(), SESSION)))).toEqual([2, 1])
  expect(ids(controlsOf(store.getState(), SESSION).queue)).toEqual([1, 2])
})

test.each([
  ["still waits", 2, twoWaiting(REVISION + 1), QUEUE_STALE_TEXT],
  ["is gone", 1, twoWaiting(REVISION + 1, [entry(1, "first")]), QUEUE_REFUSAL_TEXTS.gone],
] as const)("a stale move whose entry %s is sent %d times, then snaps back and says why", async (_, sent, latest, notice) => {
  const [store, agent] = await queued()
  agent.answers[QUEUE_PLACE] = { outcome: { status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 }, queue: latest }

  expect(await store.getState().moveQueued(SESSION, PLACE_FIRST)).toBe(false)

  expect(agent.requests(QUEUE_PLACE).map((params) => params.expectedRevision)).toEqual([REVISION, REVISION + 1].slice(0, sent))
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queueMoves: [], queueNotice: noticeOf(notice) })
  expect(ids(shownQueue(controlsOf(store.getState(), SESSION)))).toEqual(ids(latest))
})

test.each([
  ["refuses snaps back with that reason's text", "crossesCompact", QUEUE_REFUSAL_TEXTS.crossesCompact],
  ["had nothing to change for keeps the order and says nothing", undefined, null],
])("a move the owner %s", async (_, reason, notice) => {
  const [store, agent] = await queued()
  agent.answers[QUEUE_PLACE] = { outcome: { status: "notApplied", reason }, queue: twoWaiting(REVISION) }

  expect(await store.getState().moveQueued(SESSION, PLACE_FIRST)).toBe(false)

  expect(agent.requests(QUEUE_PLACE)).toEqual([{ sessionId: SESSION, expectedRevision: REVISION, id: 2, before: 1 }])
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queueMoves: [], queueNotice: noticeOf(notice) })
  expect(ids(shownQueue(controlsOf(store.getState(), SESSION)))).toEqual([1, 2])
})

const STEP_FIRST_DOWN: QueueMove = { kind: "step", id: 1, up: false }

test.each([
  ["a listing another controller changed shows it moved", [entry(1, "first"), entry(2, "second"), entry(3, "third"), entry(4, "fourth")], [2, 1, 3, 4]],
  ["a listing that already took it shows it once", [entry(2, "second"), entry(1, "first"), entry(3, "third")], [2, 1, 3]],
])("a step in flight over %s", (_, items, order) => {
  const controls = { ...NO_CONTROLS, queue: twoWaiting(REVISION + 1, items), queueMoves: [{ move: STEP_FIRST_DOWN, sent: { kind: "place", id: 1, before: 3 } as const }] }

  expect(ids(shownQueue(controls))).toEqual(order)
})

test("moves the owner refuses one after another each give their own notice", async () => {
  const [store, agent] = await queued(EDITING_FEATURES, THREE_WAITING)
  placing(agent, THREE_WAITING, () => true)
  const notices = new Set<QueueNotice | null>()
  const unsubscribe = store.subscribe((state) => void notices.add(controlsOf(state, SESSION).queueNotice))

  await Promise.all([store.getState().moveQueued(SESSION, PLACE_FIRST), store.getState().moveQueued(SESSION, PLACE_LAST)])
  unsubscribe()

  expect([...notices].filter((notice) => notice !== null)).toEqual([{ text: QUEUE_REFUSAL_TEXTS.crossesCompact }, { text: QUEUE_REFUSAL_TEXTS.crossesCompact }])
})

test("a move that fails takes the moves behind it along, so only it reports the failure", async () => {
  const [store, agent] = await queued()
  agent.refusals[QUEUE_PLACE] = { code: CONNECTION_LOST, message: CONNECTION_LOST_TEXT }

  const results = await Promise.allSettled([store.getState().moveQueued(SESSION, PLACE_FIRST), store.getState().moveQueued(SESSION, PLACE_LAST)])

  expect(results.map((result) => result.status)).toEqual(["rejected", "fulfilled"])
  expect([agent.requests(QUEUE_PLACE).length, controlsOf(store.getState(), SESSION).queueMoves]).toEqual([1, []])
})

test.each([
  ["reads the whole prompt and replaces its attachments", EDITING_FEATURES, [{ type: "text", text: QUEUED_TEXT }], true],
  ["takes its summary and keeps its attachments", FEATURES, [], false],
])("editing a queued prompt %s, and saving it brings the draft back", async (_, features, fetched, replaces) => {
  const [store, agent] = await queued(features, twoWaiting(REVISION, [entry(1, QUEUED_TEXT)]))
  agent.answers[QUEUE_GET] = { prompt: fetched }
  store.getState().setDraft(SESSION, draft(HALF_WRITTEN))

  await store.getState().editQueued(SESSION, 1)
  expect(store.getState().drafts[SESSION]?.text).toBe(QUEUED_TEXT)
  store.getState().setDraft(SESSION, draft(EDITED_TEXT))
  agent.answers[QUEUE_EDIT] = { outcome: { status: "applied" }, queue: twoWaiting(REVISION + 1, [entry(1, EDITED_TEXT)]) }

  expect(await store.getState().saveQueueEdit(SESSION)).toBe(true)

  expect(agent.requests(QUEUE_GET)).toEqual(replaces ? [{ sessionId: SESSION, id: 1 }] : [])
  expect(agent.requests(QUEUE_EDIT)).toEqual([
    { sessionId: SESSION, expectedRevision: REVISION, id: 1, prompt: [{ type: "text", text: EDITED_TEXT }], ...(replaces && { replaceAttachments: true }) },
  ])
  expect(controlsOf(store.getState(), SESSION).queueEdit).toBeNull()
  expect(store.getState().drafts[SESSION]).toEqual(draft(HALF_WRITTEN))
})

test("a queued prompt with a folded paste opens for editing with its chip, and saving sends the fold back", async () => {
  const pasted = `${QUEUED_TEXT}\n${PASTED_LOG}`
  const folds = { caudra: { pasteRanges: [{ start: QUEUED_TEXT.length + 1, end: pasted.length }] } }
  const [store, agent] = await queued(EDITING_FEATURES, twoWaiting(REVISION, [entry(1, QUEUED_TEXT)]))
  agent.answers[QUEUE_GET] = { prompt: [{ type: "text", text: pasted, _meta: folds }] }

  await store.getState().editQueued(SESSION, 1)
  const editing = store.getState().drafts[SESSION]!
  agent.answers[QUEUE_EDIT] = { outcome: { status: "applied" }, queue: twoWaiting(REVISION + 1) }
  await store.getState().saveQueueEdit(SESSION)

  expect(editing).toMatchObject({ text: `${QUEUED_TEXT}\n${pasteLabel({ id: 1, text: PASTED_LOG })}`, pastes: [{ id: 1, text: PASTED_LOG }] })
  expect(agent.requests(QUEUE_EDIT)).toMatchObject([{ prompt: [{ type: "text", text: pasted, _meta: folds }] }])
})

test("context added from outside while a queued prompt is open goes to the draft its edit set aside, and says so", async () => {
  const [store, agent] = await queued(FEATURES, twoWaiting(REVISION, [entry(1, QUEUED_TEXT)]))
  store.getState().setDraft(SESSION, draft(HALF_WRITTEN))
  await store.getState().editQueued(SESSION, 1)

  expect(store.getState().addContext(SESSION, { label: CITED, text: CITED })).toBe(true)
  agent.answers[QUEUE_EDIT] = { outcome: { status: "applied" }, queue: twoWaiting(REVISION + 1) }
  const edited = store.getState().drafts[SESSION]?.attachments
  await store.getState().saveQueueEdit(SESSION)

  expect(edited).toEqual([])
  expect(store.getState().drafts[SESSION]?.attachments.map((item) => item.name)).toEqual([CITED])
  expect(toast.getHistory().some((shown) => "title" in shown && shown.title === ADDED_TO_STASH)).toBe(true)
})

test("saving an edit follows the prompt by its message id when it waits under a new id", async () => {
  const [store, agent] = await queued(FEATURES, twoWaiting(REVISION, [entry(1, QUEUED_TEXT)]))
  await store.getState().editQueued(SESSION, 1)
  store.getState().receiveOwnerQueue(SESSION, twoWaiting(REVISION + 1, [{ ...entry(1, QUEUED_TEXT), id: TAKEN_OVER_ID }]))
  agent.answers[QUEUE_EDIT] = { outcome: { status: "applied" }, queue: twoWaiting(REVISION + 2) }

  await store.getState().saveQueueEdit(SESSION)

  expect(agent.requests(QUEUE_EDIT)).toMatchObject([{ expectedRevision: REVISION + 1, id: TAKEN_OVER_ID }])
})

test("an edited prompt that moved on to replace the run counts as gone, so saving sends no edit", async () => {
  const [store, agent] = await queued(FEATURES, twoWaiting(REVISION, [entry(1, QUEUED_TEXT)]))
  await store.getState().editQueued(SESSION, 1)
  store.getState().receiveOwnerQueue(SESSION, twoWaiting(REVISION + 1, [{ ...entry(1, QUEUED_TEXT, "interrupt"), id: TAKEN_OVER_ID }]))

  expect(await store.getState().saveQueueEdit(SESSION)).toBe(false)

  expect(agent.requests(QUEUE_EDIT)).toEqual([])
})

test("a reload while a queued prompt is open in the composer brings back the user's own draft", async () => {
  const saved = new Map<string, string>()
  const storage = { getItem: (key: string) => saved.get(key) ?? null, setItem: (key: string, value: string) => void saved.set(key, value), removeItem: (key: string) => void saved.delete(key) }
  const agent = listing(EDITING_FEATURES)
  agent.answers[QUEUE_LIST] = twoWaiting(REVISION, [entry(1, QUEUED_TEXT)])
  agent.answers[QUEUE_GET] = { prompt: [{ type: "text", text: QUEUED_TEXT }] }
  const [store] = await opened(agent, storage)
  await store.getState().refreshQueue(SESSION)
  store.getState().setDraft(SESSION, draft(HALF_WRITTEN))

  await store.getState().editQueued(SESSION, 1)
  store.getState().setDraft(SESSION, draft(EDITED_TEXT))
  const [reloaded] = await opened(new OwnerAgent(), storage)

  expect(reloaded.getState().drafts[SESSION]?.text).toBe(HALF_WRITTEN)
})

test("a prompt sent clears the queue's last notice", async () => {
  const [store] = await opened()
  store.getState().patchControls(SESSION, { queueNotice: noticeOf(QUEUE_STALE_TEXT) })

  expect(store.getState().submitDraft(SESSION, draft("next"), "queue")).toBe(true)

  expect(controlsOf(store.getState(), SESSION).queueNotice).toBeNull()
})

test("editing a prompt that already left the queue says so and keeps the draft", async () => {
  const [store, agent] = await queued()
  agent.answers[QUEUE_GET] = { prompt: null }
  store.getState().setDraft(SESSION, draft(HALF_WRITTEN))

  await store.getState().editQueued(SESSION, 1)

  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queueEdit: null, queueNotice: noticeOf(QUEUE_REFUSAL_TEXTS.gone) })
  expect(store.getState().drafts[SESSION]).toEqual(draft(HALF_WRITTEN))
})

function runUpdate(runId: number) {
  return {
    method: "session/update",
    params: { sessionId: SESSION, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "hi" } }, _meta: { caudra: { runId } } },
  }
}

test.each([
  ["stale", CANCEL_STALE_TEXT],
  ["idle", CANCEL_IDLE_TEXT],
] as const)("stop names the run the page last saw, and says quietly when the owner answers %s", async (status, text) => {
  const [store, agent] = await opened()
  agent.answers[SESSION_CANCEL] = { _meta: { caudra: { cancel: CANCELLATION_REPORTS_THE_OWNER_RECEIPT_AS_SUCCESS[status] } } }
  agent.push(runUpdate(RUN))
  await until(() => controlsOf(store.getState(), SESSION).runId === RUN)

  store.getState().stop(SESSION)
  await until(() => notices(store).length > 0)

  expect(agent.requests(SESSION_CANCEL)).toEqual([{ sessionId: SESSION, _meta: { caudra: { runId: RUN } } }])
  expect(agent.requests(PLAIN_CANCEL)).toEqual([])
  expect(notices(store)).toEqual([text])
  expect(store.getState().chatError).toBeNull()
})

test("stop in a session that fences no cancel cancels whatever runs", async () => {
  const agent = new OwnerAgent()
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features: [QUEUE_LANES_FEATURE] } } }
  const [store] = await opened(agent)

  store.getState().stop(SESSION)
  await until(() => agent.requests(PLAIN_CANCEL).length === 1)

  expect(agent.requests(SESSION_CANCEL)).toEqual([])
})

test("a prompt another controller sent carries its label", async () => {
  const [store, agent] = await opened()

  agent.push({
    method: "session/update",
    params: {
      sessionId: SESSION,
      update: { sessionUpdate: "user_message_chunk", messageId: "m9", content: { type: "text", text: "from the phone" } },
      _meta: { caudra: { controller: { id: "c1", label: PHONE } } },
    },
  })
  await until(() => store.getState().attributions[SESSION] !== undefined)

  expect(store.getState().attributions[SESSION]).toEqual({ m9: PHONE })
})

function question(id: number | string, requestId: string) {
  return {
    id,
    method: NATIVE_QUESTION,
    params: {
      sessionId: SESSION,
      question: { request_id: requestId, questions: [{ question: "Deploy?", header: "Deploy", options: [{ label: "Yes", description: "" }], multiple: false }] },
      subagentId: null,
    },
  }
}

test("a native question answered here replies its labels and announces nothing", async () => {
  const [store, agent] = await opened()
  agent.push(question(ASKED, QUESTION_ID))
  await until(() => store.getState().sessions[SESSION].asks.length === 1)
  const [ask] = store.getState().sessions[SESSION].asks

  store.getState().answer(ask.requestId, questionReply([["Yes"]]))
  await until(() => agent.replies.length === 1)
  agent.push({ method: QUESTION_RESOLVED, params: { sessionId: SESSION, requestId: QUESTION_ID, status: "answered", by: { controller: { label: "Web" } } } })
  agent.push({ method: QUESTION_RESOLVED, params: { sessionId: SESSION, requestId: "q-2", status: "answered", by: { controller: { label: PHONE } } } })
  await until(() => notices(store).length > 0)

  expect(ask).toMatchObject({ kind: "question", nativeId: QUESTION_ID })
  expect(agent.replies[0]).toMatchObject({ id: ASKED, result: { reply: '[["Yes"]]' } })
  expect(notices(store)).toEqual([`Question answered from ${PHONE}.`])
})

test.each([
  ["answered", "user", ANSWERED_IN_TUI],
  ["closed", null, CLOSED_UNANSWERED],
] as const)("a native question resolved as %s in the TUI closes its card and says so without the value", async (status, by, text) => {
  const [store, agent] = await opened()
  agent.push(question(ASKED, QUESTION_ID))
  await until(() => store.getState().sessions[SESSION].asks.length === 1)

  agent.push({ method: CANCEL_REQUEST, params: { requestId: ASKED } })
  agent.push({ method: QUESTION_RESOLVED, params: { sessionId: SESSION, requestId: QUESTION_ID, status, by } })
  await until(() => notices(store).length > 0)

  expect(store.getState().sessions[SESSION].asks).toEqual([])
  expect(notices(store)).toEqual([text])
})

test("a boundary mutes controls, loads the session again, and keeps the draft", async () => {
  const [store, agent] = await opened()
  store.getState().setDraft(SESSION, draft(HALF_WRITTEN))
  agent.answers["session/load"] = { _meta: { caudra: { features: [QUEUE_LANES_FEATURE] } } }
  const seen = new Set<string>()
  store.subscribe((state) => void seen.add(state.sessions[SESSION].readiness))

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 4, epoch: 1, historyRevision: 2, runId: NEXT_RUN } })
  await until(() => agent.requests("session/load").length === 1)
  await until(() => store.getState().sessions[SESSION].readiness === "ready")

  expect(seen).toContain("loading")
  expect(controlsOf(store.getState(), SESSION).runId).toBe(NEXT_RUN)
  expect(sessionFeatures(store.getState(), SESSION)).toEqual([QUEUE_LANES_FEATURE])
  expect(store.getState().drafts[SESSION]).toEqual(draft(HALF_WRITTEN))
})

test("refreshing a partial turn keeps review notes and unanswered deferred questions", async () => {
  const [store, agent] = await opened()
  const note: ReviewNote = {
    id: "note", label: ASSISTANT_LABEL, quote: CITED, comment: HALF_WRITTEN, range: [0, 0],
    source: { key: CITED, label: ASSISTANT_LABEL, text: CITED },
  }
  store.getState().saveReviewNote(SESSION, note)
  const pending = question(ASKED, QUESTION_ID)
  const delivery = { kind: "deferred", task_id: QUESTION_ID, docked: true }
  agent.push({ ...pending, params: { ...pending.params, question: { ...pending.params.question, delivery } } })
  await until(() => store.getState().sessions[SESSION].asks.length === 1)

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, reason: "replayOverflow" } })
  await until(() => agent.requests("session/load").length === 1 && store.getState().sessions[SESSION].readiness === "ready")
  expect(store.getState().reviewNotes[SESSION]).toEqual([note])
  expect(store.getState().sessions[SESSION].asks).toMatchObject([{ requestId: ASKED, delivery }])
  store.getState().answer(ASKED, questionReply([["Yes"]]))
  await until(() => agent.replies.length === 1)
  expect(agent.replies[0]).toMatchObject({ id: ASKED })
})

test("a boundary that moved the session loads it again from where it works now", async () => {
  const [store, agent] = await opened()

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 4, runId: NEXT_RUN, cwd: MOVED_TO } })
  await until(() => agent.requests("session/load").length === 1)

  expect(agent.requests("session/load")[0]).toMatchObject({ sessionId: SESSION, cwd: MOVED_TO })
  expect(store.getState().sessions[SESSION].cwd).toBe(MOVED_TO)
})

test("a load that names where the session works now follows a move whose notice never came", async () => {
  const [store, agent] = await opened()
  agent.answers["session/load"] = { _meta: { caudra: { cwd: MOVED_TO } } }

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 4, reason: "replayOverflow" } })
  await until(() => store.getState().sessions[SESSION].cwd === MOVED_TO)
  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 5 } })
  await until(() => agent.requests("session/load").length === 2)

  expect(agent.requests("session/load")[1]).toMatchObject({ sessionId: SESSION, cwd: MOVED_TO })
})

function draft(text: string) {
  return { text, attachments: [] }
}

function prompts(agent: OwnerAgent) {
  return agent.requests("session/prompt").map((params) => ({
    text: (params.prompt as { text: string }[])[0].text,
    delivery: (params._meta as { caudra: { delivery?: string } }).caudra.delivery,
  }))
}

test.each(["interrupt", "queue"] as const)("a prompt sent to %p while a run goes says so", async (delivery) => {
  const [store, agent] = await opened()
  store.getState().submitDraft(SESSION, draft("first"), "queue")

  expect(store.getState().submitDraft(SESSION, draft("next"), delivery)).toBe(true)
  await until(() => prompts(agent).length === 2)

  expect(prompts(agent)[1]).toEqual({ text: "next", delivery })
})

test.each([
  [FEATURES, true],
  [[QUEUE_LANES_FEATURE], false],
  [[COMPACT_FEATURE, CANCEL_FEATURE], false],
])("/compact while a run goes with controls %p waits in the queue: %p", async (features, queued) => {
  const agent = new OwnerAgent()
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features } } }
  const [store] = await opened(agent)
  store.getState().submitDraft(SESSION, draft("first"), "queue")

  expect(store.getState().submitDraft(SESSION, draft(COMPACT_PROMPT), "queue")).toBe(queued)
})
