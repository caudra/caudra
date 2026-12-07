import type { AppDetail, AppRun, AppSummary } from "@/apps/api"

/** Answers of the apps page's routes, as the server writes them, for tests. */
export const APP = "standup"
export const ACTIVE_REVISION = "a1b2c3d4e5f6a7b8c9d0"
export const OLDER_REVISION = "0f9e8d7c6b5a49382716"
export const DAILY = "daily"
export const PUSHED = "pushed"
export const RUN_ID = "aprun_01j2jxsb4pex5vsjsg42ctg1c0"
const AT = 1_700_000_000_000

export function summary(extra: Partial<AppSummary> = {}): AppSummary {
  return {
    name: APP,
    description: "Posts yesterday's commits every morning.",
    revision: ACTIVE_REVISION,
    ui: false,
    tools: [],
    shadowed: false,
    health: "ok",
    reasons: [],
    last_run: null,
    running: null,
    changes_at: null,
    next_fire: null,
    paused_triggers: 0,
    ...extra,
  }
}

export function detail(extra: Partial<AppDetail> = {}): AppDetail {
  return {
    name: APP,
    description: "Posts yesterday's commits every morning.",
    revision: ACTIVE_REVISION,
    activated_at: AT,
    ui: true,
    shadowed: false,
    health: "ok",
    reasons: [],
    last_run: { run: RUN_ID, tool: "post", status: "completed", principal: "trigger", started_at: AT, finished_at: AT + 1200 },
    running: null,
    changes_at: null,
    tools: [
      { name: "notes", description: "Reads the notes.", read_only: true, destructive: false },
      { name: "post", description: "Posts the summary.", read_only: false, destructive: false },
    ],
    triggers: [
      { kind: "schedule", cron: "0 9 * * 1-5", timezone: "UTC", name: DAILY, next: AT + 3_600_000, active_since: AT, paused_at: null, last: null },
      { kind: "webhook", secret: "HOOK_SECRET", scheme: "github", name: PUSHED, next: null, active_since: AT, paused_at: null, last: null },
    ],
    revisions: [
      { revision: ACTIVE_REVISION, published_at: AT, state_version: 1, active: true },
      { revision: OLDER_REVISION, published_at: AT - 86_400_000, state_version: 1, active: false },
    ],
    bindings: [],
    state: { bytes: 2048, limit: 16 * 1024 * 1024 },
    ...extra,
  }
}

export function run(extra: Partial<AppRun> = {}): AppRun {
  return {
    run: RUN_ID,
    tool: "post",
    revision: ACTIVE_REVISION,
    principal: "trigger",
    principal_id: DAILY,
    occurrence: "2026-12-07T09:00:00Z",
    status: "completed",
    input_digest: "sha256:aa",
    outcome: { result_bytes: 42, logs: [] },
    effects: [{ kind: "http", method: "POST", origin: "https://chat.example.com", path: "/hooks/standup", status: 200 }],
    started_at: AT,
    finished_at: AT + 1200,
    ...extra,
  }
}
