import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"

import { caudraMeta, subagentReport } from "@/acp/meta"
import { structuredEventNotificationSchema, structuredTool } from "@/acp/structured"
import { splitChildSession } from "@/chat/children/session"
import { taskTranscriptResultSchema, taskTranscriptSavedSchema } from "@/sessions/meta"

const RECORDED = new URL("../../e2e/fixtures/", import.meta.url)
const CAPTURE_DIRS = ["children", "early"]
/** Events a structured connection hears that the controls read, not the transcript. */
const RUNTIME_EVENTS = new Set(["retry"])
const SESSIONS_CAPTURES = new Set(["children/transcript.jsonl", "children/reload.jsonl"])
const SPAWNED = "_caudra/subagent/spawned"
const TOOL_UPDATES = new Set(["tool_call", "tool_call_update"])
const PERMISSION_KINDS = new Set(["allow_once", "allow_always", "reject_once", "reject_always"])

interface Update {
  sessionUpdate?: string
  toolCallId?: string
  _meta?: unknown
}

interface Frame {
  method?: string
  params?: {
    sessionId?: string
    event?: { type?: string }
    update?: Update
    toolCall?: { toolCallId?: string; _meta?: unknown }
    options?: { kind?: string }[]
  }
  result?: { taskId?: unknown; updates?: Update[] }
}

const captures = CAPTURE_DIRS.flatMap((dir) =>
  readdirSync(new URL(`${dir}/`, RECORDED))
    .filter((file) => file.endsWith(".jsonl"))
    .map((file) => `${dir}/${file}`)
)

function framesOf(name: string): Frame[] {
  return readFileSync(new URL(name, RECORDED), "utf8")
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => JSON.parse(line) as Frame)
}

describe("recorded wire", () => {
  test.each(captures)("every structured event of %s parses", (name) => {
    const refused = framesOf(name)
      .filter((frame) => frame.method === "_caudra/event" && !RUNTIME_EVENTS.has(frame.params?.event?.type ?? ""))
      .filter((frame) => !structuredEventNotificationSchema.safeParse(frame.params).success)
    expect(refused).toEqual([])
  })

  test.each(captures)("every transcript save and page of %s parses", (name) => {
    const frames = framesOf(name)
    const saves = frames.filter((frame) => frame.method === "_caudra/event" && frame.params?.event?.type === "task_transcript_saved")
    const pages = frames.filter((frame) => frame.result?.taskId !== undefined && frame.result.updates !== undefined)
    expect(saves.filter((frame) => !taskTranscriptSavedSchema.safeParse(frame.params).success)).toEqual([])
    expect(pages.filter((frame) => !taskTranscriptResultSchema.safeParse(frame.result).success)).toEqual([])
  })

  test.each(captures)("every call update of %s, live or on a page, carries Caudra fields that parse", (name) => {
    const frames = framesOf(name)
    const live = frames.filter((frame) => frame.method === "session/update").map((frame) => frame.params?.update)
    const paged = frames.flatMap((frame) => frame.result?.updates ?? [])
    const refused = [...live, ...paged]
      .filter((update) => TOOL_UPDATES.has(update?.sessionUpdate ?? "") && update?._meta !== undefined)
      .filter((update) => structuredTool(update?._meta) === undefined)
      .map((update) => update?.toolCallId)
    expect(refused).toEqual([])
  })

  test.each(captures)("every permission ask of %s parses, and one a child asks names that child", (name) => {
    for (const ask of framesOf(name).filter((frame) => frame.method === "session/request_permission")) {
      const toolCall = ask.params?.toolCall
      expect(toolCall?.toolCallId).toBeString()
      expect(ask.params?.options?.every((option) => PERMISSION_KINDS.has(option.kind ?? ""))).toBe(true)
      if (toolCall?._meta !== undefined) expect(structuredTool(toolCall._meta)).toBeDefined()
      const child = splitChildSession(ask.params?.sessionId ?? "")
      if (child !== null) expect(caudraMeta(toolCall?._meta).subagentId).toBe(child.subagentId)
    }
  })

  test.each(captures)("a spawned child of %s names its session only on a Sessions capture", (name) => {
    const reports = framesOf(name)
      .filter((frame) => frame.method === SPAWNED)
      .map((frame) => subagentReport(frame.params))
    const sessions = SESSIONS_CAPTURES.has(name)
    for (const report of reports) {
      expect(report?.childSessionId !== undefined).toBe(sessions)
      expect(report?.parentToolCallId !== undefined).toBe(sessions)
      if (sessions) expect(report?.childSessionId).toBe(`${report?.sessionId}/${report?.subagentId}`)
    }
  })
})
