import { expect, test } from "bun:test"

import type { RunSummary } from "@/apps/api"
import {
  boundText,
  durationText,
  grantText,
  lastRunText,
  MCP_SERVICE,
  needsIntegrations,
  nextTriggerText,
  NO_RUNS,
  reasonText,
  relativeTime,
  scheduleText,
  SESSION_SERVICE,
} from "@/apps/text"

const NOW = 1_700_000_000_000
const MINUTE_MS = 60_000
const HOUR_MS = 60 * MINUTE_MS
const RUN: RunSummary = { run: "aprun_1", tool: "post", status: "completed", principal: "trigger", started_at: NOW - 2 * HOUR_MS, finished_at: null }

test.each([
  ["* * * * *", null, "Every minute"],
  ["*/10 * * * *", "Europe/Berlin", "Every 10 minutes, Europe/Berlin"],
  ["15 * * * *", null, "Every hour at :15"],
  ["0 */6 * * *", null, "Every 6 hours at :00"],
  ["0 9 * * *", "UTC", "Every day at 09:00, UTC"],
  ["30 8 * * 1-5", null, "Weekdays at 08:30"],
  ["0 9 * * 1", null, "Every Monday at 09:00"],
  ["0 9 * * 1,5", null, "Monday and Friday at 09:00"],
  ["0 9 1 * *", null, "Day 1 of every month at 09:00"],
  ["0 9 1 1 *", null, "Cron 0 9 1 1 *"],
  ["not cron", null, "Cron not cron"],
])("%s in %p reads %p", (cron, zone, text) => {
  expect(scheduleText(cron, zone)).toBe(text)
})

test.each([
  [NOW - 3 * MINUTE_MS, "3 minutes ago"],
  [NOW + 5 * MINUTE_MS, "in 5 minutes"],
  [NOW - HOUR_MS, "1 hour ago"],
  [NOW + 24 * HOUR_MS, "tomorrow"],
  [NOW - 24 * HOUR_MS, "yesterday"],
  [NOW + 1, "now"],
  [NOW, "now"],
])("%p from now reads %p", (at, text) => {
  expect(relativeTime(at, NOW)).toBe(text)
})

test.each([
  [340, "340 ms"],
  [4_200, "4.2 s"],
  [185_000, "3 min 5 s"],
])("%p ms reads %p", (ms, text) => {
  expect(durationText(ms)).toBe(text)
})

test.each([
  ["a finished run says how it ended and when", { running: null, last_run: { ...RUN, status: "failed", finished_at: NOW - 2 * HOUR_MS } }, "Failed 2 hours ago"],
  ["a run still going says when it started", { running: { ...RUN, status: "started", started_at: NOW - 3 * MINUTE_MS }, last_run: { ...RUN, finished_at: NOW - HOUR_MS } }, "Started 3 minutes ago"],
  ["an app that never ran says so", { running: null, last_run: null }, NO_RUNS],
] as const)("%s", (_, app, text) => {
  expect(lastRunText(app, NOW)).toBe(text)
})

test("the next trigger reads how far off it is", () => {
  expect(nextTriggerText(NOW + 5 * MINUTE_MS, NOW)).toBe("Next trigger in 5 minutes")
})

test("a removed connection says what to connect and sends the user to Integrations", () => {
  const reason = { kind: "connection_gone", role: "tracker", service: "jira", connection: "jira-1", label: "alice on acme" } as const
  expect(reasonText(reason).title).toBe("Role tracker uses alice on acme, which was removed")
  expect(needsIntegrations(reason)).toBe(true)
})

test("a message target without a session is fixed by the agent, not on Integrations", () => {
  expect(needsIntegrations({ kind: "unbound", role: "standup", service: SESSION_SERVICE })).toBe(false)
})

test("an MCP role without a server is fixed by the agent, not on Integrations", () => {
  expect(needsIntegrations({ kind: "unbound", role: "tracker", service: MCP_SERVICE })).toBe(false)
})

test.each([
  [{ kind: "mcp_server_gone", role: "tracker", server: "linear", cause: "disabled" }, "Role tracker uses MCP server linear, which is disabled"],
  [{ kind: "mcp_unusable", role: "tracker", server: "linear", cause: "sign_in" }, "Role tracker cannot use MCP server linear: it needs you to sign in"],
  [{ kind: "decisions_unavailable", cause: "credential" }, "The app cannot ask the decision engine: its key is missing"],
  [{ kind: "embeddings_unavailable", cause: "refused" }, "The app cannot ask the embedding endpoint: it refused its key"],
] as const)("%o reads %p and is not fixed on Integrations", (reason, title) => {
  expect(reasonText(reason).title).toBe(title)
  expect(needsIntegrations(reason)).toBe(false)
})

test("an MCP binding names its server and says which tools may write", () => {
  const binding = { service: MCP_SERVICE, connection: "linear", label: "linear", identity: "digest", methods: ["list_issues", "create_issue*"] }
  expect(boundText(binding)).toBe("MCP linear")
  expect(grantText(binding)).toBe("list_issues, create_issue (writes)")
})

test("a connection binding names its service and user, and lists its write methods", () => {
  const binding = { service: "jira", connection: "jira-1", label: "acme", identity: "alice", methods: ["POST"] }
  expect(boundText(binding)).toBe("acme (jira) as alice")
  expect(grantText(binding)).toBe("POST")
})
