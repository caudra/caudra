import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import type { ZodType } from "zod"

import { structuredEventNotificationSchema, structuredEventSchema } from "../acp/structured"
import { GOAL_STATE_FEATURE, REVERT_AT_FEATURE } from "../acp/controls"
import { shellBackgroundResultSchema, shellConflictSchema, shellControlRequestSchema } from "../acp/shell"
import { taskOutputRequestSchema, taskOutputSchema } from "../acp/tasks"
import {
  FEATURES, agentExtensionsSchema, favoriteCatalogSchema, favoriteParamsSchema, forkBeforeSchema, promptEchoSchema,
  promptMetaSchema, queueAdmissionSchema, queueChangedSchema, queueDeliverySchema, queueEditSchema, queueGetResultSchema,
  queueGetSchema, queueListSchema, queueMoveSchema, queueMutationSchema, queuePlaceSchema, queueRemoveSchema,
  queueSendSchema, queuedPromptSchema, renameResultSchema, renameSchema, retrySchema, rewindResultSchema, rewindSchema,
  sessionChangeSchema, sessionListRequestSchema, sessionListSchema, sessionLoadTailSchema, sessionPageSchema, sessionSearchSchema,
  SESSION_TRANSCRIPT_FEATURE, sessionTranscriptMetaSchema, sessionTranscriptResultSchema, sessionTranscriptSchema,
  sessionPlacementSchema, taskBackgroundResultSchema, taskBackgroundSchema, taskGuideResultSchema, taskGuideSchema, taskListResultSchema, taskListSchema,
  taskTranscriptResultSchema, taskTranscriptSavedSchema, taskTranscriptSchema,
} from "./meta"

const fixtures = new URL("../../../src/sessions/fixtures/", import.meta.url)
const SCHEMAS: Record<string, ZodType> = {
  "acp/initialize-extensions.json": agentExtensionsSchema,
  "acp/models-favorite.json": favoriteParamsSchema,
  "acp/models-list.json": favoriteCatalogSchema,
  "acp/prompt-echo.json": promptEchoSchema,
  "acp/prompt-queued.json": queuedPromptSchema,
  "acp/queue-admission.json": queueAdmissionSchema,
  "acp/queue-changed.json": queueChangedSchema,
  "acp/queue-delivery.json": queueDeliverySchema,
  "acp/queue-edit.json": queueEditSchema,
  "acp/queue-get-result.json": queueGetResultSchema,
  "acp/queue-get.json": queueGetSchema,
  "acp/queue-list.json": queueListSchema,
  "acp/queue-move.json": queueMoveSchema,
  "acp/queue-mutation.json": queueMutationSchema,
  "acp/queue-place-refused.json": queueMutationSchema,
  "acp/queue-place.json": queuePlaceSchema,
  "acp/queue-remove.json": queueRemoveSchema,
  "acp/queue-send-refused.json": queueMutationSchema,
  "acp/queue-send.json": queueSendSchema,
  "acp/session-fork.json": forkBeforeSchema,
  "acp/session-list-request.json": sessionListRequestSchema,
  "acp/session-list-space-request.json": sessionListRequestSchema,
  "acp/session-list-space.json": sessionListSchema,
  "acp/session-list.json": sessionListSchema,
  "acp/session-load-tail.json": sessionLoadTailSchema,
  "acp/session-rewind-result.json": rewindResultSchema,
  "acp/session-rewind.json": rewindSchema,
  "acp/session-rename-result.json": renameResultSchema,
  "acp/session-rename.json": renameSchema,
  "acp/session-retry.json": retrySchema,
  "acp/session-transcript-result.json": sessionTranscriptResultSchema,
  "acp/session-transcript.json": sessionTranscriptSchema,
  "acp/shell-background-result.json": shellBackgroundResultSchema,
  "acp/shell-control-conflict.json": shellConflictSchema,
  "acp/shell-control.json": shellControlRequestSchema,
  "acp/task-background.json": taskBackgroundSchema,
  "acp/task-background-cancelling.json": taskBackgroundResultSchema,
  "acp/task-background-moved.json": taskBackgroundResultSchema,
  "acp/task-background-result.json": taskBackgroundResultSchema,
  "acp/task-guide-result.json": taskGuideResultSchema,
  "acp/task-guide.json": taskGuideSchema,
  "acp/task-list-result.json": taskListResultSchema,
  "acp/task-list.json": taskListSchema,
  "acp/task-output.json": taskOutputRequestSchema,
  "acp/task-output-call.json": taskOutputRequestSchema,
  "acp/task-output-event.json": structuredEventNotificationSchema,
  "acp/task-output-result.json": taskOutputSchema,
  "acp/task-transcript-child-result.json": taskTranscriptResultSchema,
  "acp/task-transcript-end.json": taskTranscriptSchema,
  "acp/task-transcript-invocation.json": taskTranscriptSchema,
  "acp/task-transcript-result.json": taskTranscriptResultSchema,
  "acp/task-transcript-saved.json": taskTranscriptSavedSchema,
  "acp/task-transcript.json": taskTranscriptSchema,
  "serve/session-change.json": sessionChangeSchema,
  "serve/session-page.json": sessionPageSchema,
  "serve/session-placement.json": sessionPlacementSchema,
  "serve/session-search.json": sessionSearchSchema,
}

describe("Rust session payload contract", () => {
  test("every fixture has a schema", () => {
    const files = ["acp", "serve"].flatMap((dir) =>
      readdirSync(new URL(`${dir}/`, fixtures)).map((file) => `${dir}/${file}`))
    expect(files.sort()).toEqual(Object.keys(SCHEMAS).sort())
  })
  for (const [file, schema] of Object.entries(SCHEMAS)) {
    test(file, () => {
      const value: unknown = JSON.parse(readFileSync(new URL(file, fixtures), "utf8"))
      expect(schema.parse(value)).toEqual(value)
    })
  }
  test("rejects what the server never sends or takes", () => {
    const model = { id: "a/b", name: "b", provider: "a", contextWindow: 1, efforts: [], fast: false }
    expect(favoriteCatalogSchema.safeParse({ defaultModel: "a/b", models: [{ ...model, favorite: false }] }).success).toBe(false)
    expect(promptMetaSchema.safeParse({ caudra: { delivery: "later" } }).success).toBe(false)
    expect(queueMoveSchema.safeParse({ sessionId: "s", expectedRevision: 1, id: -1, up: true }).success).toBe(false)
    expect(queueRemoveSchema.safeParse({ sessionId: "s", promptId: "p" }).success).toBe(false)
    expect(sessionChangeSchema.safeParse({ colour: "red" }).success).toBe(false)
    expect(sessionListRequestSchema.safeParse({ _meta: { caudra: { archived: "yes" } } }).success).toBe(false)
    expect(taskGuideResultSchema.safeParse({ taskId: "t", state: "running", guidance: "later" }).success).toBe(false)
    expect(taskBackgroundResultSchema.safeParse({ outcome: "not_running" }).success).toBe(false)
    expect(taskBackgroundResultSchema.safeParse({ outcome: "detached" }).success).toBe(false)
    expect(taskTranscriptSchema.safeParse({ sessionId: "s", taskId: "t", cursor: 0, from: "end" }).success).toBe(false)
    expect(taskTranscriptSchema.safeParse({ sessionId: "s", taskId: "t", from: "start" }).success).toBe(false)
  })
  test("a transcript save reaches the structured event handler", () => {
    const value = JSON.parse(readFileSync(new URL("acp/task-transcript-saved.json", fixtures), "utf8"))
    expect(structuredEventNotificationSchema.parse(value)).toEqual(value)
  })
  test("a page's notices are the events their live runs told", () => {
    const page = taskTranscriptResultSchema.parse(JSON.parse(readFileSync(new URL("acp/task-transcript-child-result.json", fixtures), "utf8")))
    expect(page.notices?.length).toBe(1)
    for (const { event } of page.notices ?? []) expect<unknown>(structuredEventSchema.parse(event)).toEqual(event)
  })
  test("session transcript requests, tail metadata and pages use strict envelopes", () => {
    const request = { sessionId: "s", cursor: 50, snapshotId: "v1" }
    const tail = { start: 50, end: 63, prevCursor: 50, total: 63, snapshotId: "v1" }
    const page = { ...tail, start: 0, end: 50, prevCursor: null, snapshotChanged: false,
      updates: [{ sessionUpdate: "user_message_chunk", messageId: "a", content: { type: "text", text: "hello" } }] }
    expect(sessionTranscriptSchema.parse(request)).toEqual(request)
    expect(sessionTranscriptMetaSchema.parse(tail)).toEqual(tail)
    expect(sessionTranscriptResultSchema.parse(page)).toEqual(page)
    expect(sessionTranscriptSchema.safeParse({ ...request, cursor: -1 }).success).toBe(false)
    expect(sessionTranscriptMetaSchema.safeParse(page).success).toBe(false)
    expect(sessionTranscriptResultSchema.safeParse({ ...page, nextCursor: null }).success).toBe(false)
  })
  test("names the initialize features in the recording apart from those negotiated per session", () => {
    const extensions = agentExtensionsSchema.parse(
      JSON.parse(readFileSync(new URL("acp/initialize-extensions.json", fixtures), "utf8")))
    const perSession: string[] = [REVERT_AT_FEATURE, GOAL_STATE_FEATURE, SESSION_TRANSCRIPT_FEATURE]
    expect(extensions.features).toEqual(FEATURES.filter((feature) => !perSession.includes(feature)))
    expect(agentExtensionsSchema.parse({ ...extensions, features: [REVERT_AT_FEATURE] }).features).toEqual([REVERT_AT_FEATURE])
  })
})
