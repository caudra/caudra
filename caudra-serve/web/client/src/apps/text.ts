import type { AppHealth, AppSummary, HealthReason, OccurrenceStatus, RunPrincipal, RunStatus } from "@/apps/api"
import type { PillTone } from "@/lib/state-tone"

/** The service a message target's binding names: a session, never a saved connection. */
export const SESSION_SERVICE = "session"
/** The service of a binding that grants an MCP server's tools, each one that may write marked with WRITE_MARK. */
export const MCP_SERVICE = "mcp"
const WRITE_MARK = "*"
export const NO_RUNS = "No runs yet"
const SECOND_MS = 1000
const MINUTE_MS = 60 * SECOND_MS
const HOUR_MS = 60 * MINUTE_MS
const DAY_MS = 24 * HOUR_MS
const RELATIVE_UNITS: [Intl.RelativeTimeFormatUnit, number][] = [
  ["day", DAY_MS],
  ["hour", HOUR_MS],
  ["minute", MINUTE_MS],
]
const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]
const WEEKDAYS_RANGE = "1-5"
const EVERY = "*"
const STEP = /^\*\/(\d+)$/
const NUMBER = /^\d+$/
const DAY_LIST = /^[0-7](,[0-7])*$/
const CRON_FIELDS = 5
const SHORT_DIGEST = 12

/** The first characters of a revision's digest, enough to tell it from the others. */
export function shortDigest(digest: string): string {
  return digest.slice(0, SHORT_DIGEST)
}

export const HEALTH: Record<AppHealth, { label: string; tone: PillTone }> = {
  failing: { label: "Failing", tone: "error" },
  unknown: { label: "Outcome unknown", tone: "warn" },
  needs_setup: { label: "Needs setup", tone: "warn" },
  limited: { label: "Limited", tone: "warn" },
  paused: { label: "Paused", tone: "muted" },
  ok: { label: "OK", tone: "ok" },
}

export const RUN_STATUS: Record<RunStatus, { label: string; tone: PillTone }> = {
  started: { label: "Started", tone: "busy" },
  completed: { label: "Completed", tone: "ok" },
  failed: { label: "Failed", tone: "error" },
  refused: { label: "Refused", tone: "error" },
}

export const OCCURRENCE_STATUS: Record<OccurrenceStatus, { label: string; tone: PillTone }> = {
  pending: { label: "Waiting", tone: "busy" },
  leased: { label: "Starting", tone: "busy" },
  started: { label: "Running", tone: "busy" },
  completed: { label: "Completed", tone: "ok" },
  failed: { label: "Failed", tone: "error" },
  refused: { label: "Refused", tone: "error" },
  skipped: { label: "Skipped", tone: "muted" },
  limited: { label: "Limited", tone: "warn" },
}

export const PRINCIPAL: Record<RunPrincipal, string> = {
  session: "Chat session",
  device: "Web UI",
  command_line: "Command line",
  trigger: "Trigger",
}

/** What failed in a run, by the error kind it recorded. */
const ERROR_KINDS: Record<string, string> = {
  script: "the tool threw an error",
  output: "its result did not match what the tool declares",
  capability: "it reached for something the app does not declare",
  read_only: "a read-only tool tried to write",
  limit: "it hit a limit",
  cancelled: "it was cancelled",
  unknown_outcome: "a write may or may not have reached the service",
  internal: "Caudra could not run it",
}

export const UNKNOWN_OUTCOME_ADVICE =
  "A write may have reached the service before the call gave up. Caudra never sends it again. Check the service before you run the tool again."
export const STALLED_ADVICE =
  "The server may have stopped while it ran. Its state writes did not apply, but its requests may already have reached a service. Check the service, then dismiss the run so it no longer counts toward the app's health."

export function errorKindText(kind: string): string {
  return ERROR_KINDS[kind] ?? kind
}

/** One reason behind an app's health in plain words, and what to do about it. */
export function reasonText(reason: HealthReason): { title: string; advice: string } {
  switch (reason.kind) {
    case "run_failed":
      return {
        title: `${reason.tool} ${reason.status === "refused" ? "was refused" : "failed"}${reason.error ? `: ${errorKindText(reason.error)}` : ""}`,
        advice: "Open the run to read the error, then ask the agent to fix the app.",
      }
    case "trigger_failed":
      return {
        title: `Trigger ${reason.trigger} ${reason.status === "refused" ? "was refused" : "failed"}${reason.detail ? `: ${reason.detail}` : ""}`,
        advice: "Open the trigger's history to see what happened.",
      }
    case "outcome_unknown":
      return { title: `${reason.tool} may or may not have taken effect`, advice: UNKNOWN_OUTCOME_ADVICE }
    case "run_stalled":
      return { title: `${reason.tool} started ${relativeTime(reason.started_at)} and never finished`, advice: STALLED_ADVICE }
    case "unbound":
      if (reason.service === SESSION_SERVICE) return { title: `${reason.role} has no session to send messages to`, advice: `Ask the agent to bind ${reason.role} with apps.bind.` }
      return reason.service === MCP_SERVICE
        ? { title: `Role ${reason.role} has no MCP server`, advice: `Ask the agent to publish the app again or bind ${reason.role} with apps.bind.` }
        : {
            title: `Role ${reason.role} has no ${reason.service} connection`,
            advice: `Connect ${reason.service} on the Integrations page, then ask the agent to bind ${reason.role} with apps.bind.`,
          }
    case "connection_gone":
      return {
        title: `Role ${reason.role} uses ${reason.label || reason.connection}, which was removed`,
        advice: `Connect ${reason.service} again on the Integrations page, then ask the agent to bind ${reason.role} with apps.bind.`,
      }
    case "trigger_limited":
      return {
        title: `Trigger ${reason.trigger} used up its runs for the hour`,
        advice: "Caudra records further occurrences as limited without running them until the hour passes. trigger_runs_per_hour under [apps] sets the limit.",
      }
    case "trigger_paused":
      return { title: `Trigger ${reason.trigger} is paused`, advice: "It runs nothing until you resume it." }
    case "mcp_server_gone":
      return {
        title: `Role ${reason.role} uses MCP server ${reason.server}, which ${MCP_GONE[reason.cause]}`,
        advice: `Fix ${reason.server} in mcp.toml or on the MCP page, then ask the agent to bind ${reason.role} with apps.bind.`,
      }
    case "mcp_unusable":
      return { title: `Role ${reason.role} cannot use MCP server ${reason.server}: ${MCP_UNUSABLE[reason.cause].title}`, advice: MCP_UNUSABLE[reason.cause].advice }
    case "decisions_unavailable":
      return { title: `The app cannot ask the decision engine: ${DECISIONS[reason.cause].title}`, advice: DECISIONS[reason.cause].advice }
    case "embeddings_unavailable":
      return { title: `The app cannot ask the embedding endpoint: ${EMBEDDINGS[reason.cause].title}`, advice: EMBEDDINGS[reason.cause].advice }
  }
}

type McpGoneCause = Extract<HealthReason, { kind: "mcp_server_gone" }>["cause"]
type McpUnusableCause = Extract<HealthReason, { kind: "mcp_unusable" }>["cause"]
type DecisionsCause = Extract<HealthReason, { kind: "decisions_unavailable" }>["cause"]
type EmbeddingsCause = Extract<HealthReason, { kind: "embeddings_unavailable" }>["cause"]
type Explained = { title: string; advice: string }

const MCP_GONE: Record<McpGoneCause, string> = {
  removed: "was removed",
  disabled: "is disabled",
  changed: "changed since the role was granted it",
}

const MCP_UNUSABLE: Record<McpUnusableCause, Explained> = {
  sign_in: { title: "it needs you to sign in", advice: "Sign in to the server on the MCP page." },
  refused: { title: "it refuses the account you signed in with", advice: "Sign in with another account on the MCP page." },
  start_failed: { title: "it did not start", advice: "Check the server on the MCP page; its status says why." },
  tool_gone: { title: "a tool the role was granted is gone", advice: "Ask the agent to publish the app again or to bind the role with apps.bind." },
  grant_changed: { title: "a tool granted as read-only may now write", advice: "Ask the agent to bind the role again with apps.bind so you can approve the tool as one that writes." },
  config_unreadable: { title: "your MCP config did not load", advice: "Fix the error the MCP page shows for mcp.toml. Until then Caudra cannot tell whether the server changed." },
}

const DECISIONS: Record<DecisionsCause, Explained> = {
  not_configured: { title: "none is configured", advice: "Set up a decision engine on the Models page." },
  credential: { title: "its key is missing", advice: "Save the decision engine's key on the Models page." },
  refused: { title: "it refused its key", advice: "Replace the decision engine's key on the Models page." },
}

const EMBEDDINGS: Record<EmbeddingsCause, Explained> = {
  not_configured: { title: "none is configured", advice: "Set up an embedding endpoint on the Models page." },
  credential: { title: "its key is missing", advice: "Save the embedding endpoint's key on the Models page." },
  refused: { title: "it refused its key", advice: "Replace the embedding endpoint's key on the Models page." },
}

type Bound = { service: string; connection: string; label: string; identity: string; methods: string[] }

/** What a role is bound to, such as "MCP linear" or "acme (jira) as alice". */
export function boundText(binding: Bound): string {
  const name = binding.label || binding.connection
  if (binding.service === MCP_SERVICE) return `MCP ${name}`
  return `${name} (${binding.service})${binding.identity ? ` as ${binding.identity}` : ""}`
}

/** What a binding lets the role send: its write methods, or an MCP server's tools, each that may write said so. */
export function grantText(binding: Pick<Bound, "service" | "methods">): string {
  if (binding.service !== MCP_SERVICE) return binding.methods.join(", ")
  return binding.methods.map((tool) => (tool.endsWith(WRITE_MARK) ? `${tool.slice(0, -WRITE_MARK.length)} (writes)` : tool)).join(", ")
}

/** Whether fixing `reason` starts on the Integrations page. */
export function needsIntegrations(reason: HealthReason): boolean {
  return reason.kind === "connection_gone" || (reason.kind === "unbound" && reason.service !== SESSION_SERVICE && reason.service !== MCP_SERVICE)
}

/** How far `at` is from `now`, such as "3 hours ago" or "in 5 minutes". */
export function relativeTime(at: number, now = Date.now()): string {
  const elapsed = at - now
  const [unit, size] = RELATIVE_UNITS.find(([, size]) => Math.abs(elapsed) >= size) ?? ["second", SECOND_MS]
  const count = Math.trunc(Math.abs(elapsed) / size)
  if (!count) return "now"
  if (unit === "day" && count === 1) return elapsed < 0 ? "yesterday" : "tomorrow"
  const duration = `${count.toLocaleString("en")} ${unit}${count === 1 ? "" : "s"}`
  return elapsed < 0 ? `${duration} ago` : `in ${duration}`
}

/** How `app`'s newest run went and when, such as "Failed 2 hours ago", or since when it runs. */
export function lastRunText(app: Pick<AppSummary, "running" | "last_run">, now = Date.now()): string {
  const run = app.running ?? app.last_run
  if (run === null) return NO_RUNS
  return `${RUN_STATUS[run.status].label} ${relativeTime(run.finished_at ?? run.started_at, now)}`
}

export function nextTriggerText(at: number, now = Date.now()): string {
  return `Next trigger ${relativeTime(at, now)}`
}

/** How long a run took, such as "340 ms", "4.2 s" or "3 min 5 s". */
export function durationText(ms: number): string {
  if (ms < SECOND_MS) return `${Math.round(ms)} ms`
  if (ms < MINUTE_MS) return `${(ms / SECOND_MS).toFixed(1)} s`
  if (ms < HOUR_MS) return `${Math.floor(ms / MINUTE_MS)} min ${Math.round((ms % MINUTE_MS) / SECOND_MS)} s`
  return `${Math.floor(ms / HOUR_MS)} h ${Math.round((ms % HOUR_MS) / MINUTE_MS)} min`
}

function clock(hour: string, minute: string): string {
  return `${hour.padStart(2, "0")}:${minute.padStart(2, "0")}`
}

function days(field: string): string {
  const names = [...new Set(field.split(",").map((day) => WEEKDAYS[Number(day) % WEEKDAYS.length]!))]
  return names.length === 1 ? `Every ${names[0]}` : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`
}

/** When a five-field cron expression fires, in words for the shapes schedules mostly take, else the expression. */
export function scheduleText(cron: string, timezone: string | null): string {
  const fields = cron.trim().split(/\s+/)
  const zone = timezone ? `, ${timezone}` : ""
  if (fields.length !== CRON_FIELDS) return `Cron ${cron}${zone}`
  const [minute, hour, day, month, weekday] = fields as [string, string, string, string, string]
  const daily = day === EVERY && month === EVERY
  const minuteStep = STEP.exec(minute)?.[1]
  const hourStep = STEP.exec(hour)?.[1]
  if (daily && weekday === EVERY && hour === EVERY) {
    if (minute === EVERY) return `Every minute${zone}`
    if (minuteStep) return `Every ${minuteStep} minutes${zone}`
    if (NUMBER.test(minute)) return `Every hour at :${minute.padStart(2, "0")}${zone}`
  }
  if (NUMBER.test(minute) && daily && weekday === EVERY && hourStep) return `Every ${hourStep} hours at :${minute.padStart(2, "0")}${zone}`
  if (NUMBER.test(minute) && NUMBER.test(hour)) {
    const at = clock(hour, minute)
    if (daily && weekday === EVERY) return `Every day at ${at}${zone}`
    if (daily && weekday === WEEKDAYS_RANGE) return `Weekdays at ${at}${zone}`
    if (daily && DAY_LIST.test(weekday)) return `${days(weekday)} at ${at}${zone}`
    if (NUMBER.test(day) && month === EVERY && weekday === EVERY) return `Day ${day} of every month at ${at}${zone}`
  }
  return `Cron ${cron}${zone}`
}
