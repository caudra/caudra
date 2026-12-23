import type { Computer } from "@/computers/api"
import type {
  AccessQuota, FundingView, Initiation, ModelAccess, ModelChoice, NodeBuilds, NodeStatus, Retention, SeenComputer, SessionItem, TurnEvent, TurnStatus, TurnView,
} from "@/computers/node-api"
import { kindOf } from "@/computers/templates"
import type { PillTone } from "@/lib/state-tone"

const MICROS = 1_000_000
const HEX = 16
const SHORT_REVISION = 12
/** Suggested limits, which the owner can change before saving. */
const TURN_COST = 2 * MICROS
const DAILY_COST = 10 * MICROS
const DAILY_TURNS = 5
const TURN_TOKENS = 2_000_000
const TURN_ATTEMPTS = 64
const DAILY_ATTEMPTS = 500
const TURN_CONCURRENT = 1
const DAILY_CONCURRENT = 4
/** `MAX_MODELS` in `caudra-serve/src/link/registry/computers/funding.rs`. */
export const MAX_MODELS = 16

export const SESSIONS = "Sessions"
export const RUN_HERE = "Run Caudra here"
export const RUN_HERE_DETAIL = "Sessions then run inside this computer, with its files and tools. You start them from here, and this hub sends their model requests."
export const RUN_HERE_RESTARTS = "Caudra stops the computer, installs itself in private storage, and starts the computer again. Programs running in it end. Files in /home stay."
export const RUN_HERE_STARTS = "Caudra installs itself in private storage and starts the computer."
export const DATA_MOVES = "What a session reads in the computer, such as files and command output, goes to this hub and to the model you choose. That also holds for a computer with no internet access."
export const NO_SPENDING = "Turning this on spends nothing. You choose models and limits in the next step."
export const TURN_ON = "Turn on"
export const TURNING_ON = "Turning on…"
export const TURN_OFF = "Turn off…"
export const TURN_OFF_CONFIRM = "Turn off"
export const TURN_OFF_TITLE = "Turn off Caudra in this computer?"
export const TURN_OFF_DETAIL = "A session that is answering stops, and nothing in the computer can use your models. Transcripts on this hub stay. Sessions kept only in the computer can't be opened from here any more."
export const DOWNLOAD_BUILD = "Download"
export const DOWNLOADING_BUILD = "Downloading Caudra for Linux"
export const RESTART_COMPUTER = "Restart computer"
export const START_COMPUTER = "Start computer"
export const UPDATE_NODE = "Update Caudra"
export const UPDATING_NODE = "Updating…"
export const NODE_OUTDATED = "This computer has another build of Caudra than this hub. Update it before you start a session."
export const NODE_UPDATE_RUNNING = "Only Caudra restarts. The computer and its programs keep running."
export const NODE_UPDATE_STOPPED = "The new build is installed when the computer next starts."
export const NODE_REPAIR = "The last restart of Caudra in this computer was never confirmed. Update it to install it again."
export const NOT_FOR_DISPOSABLE = "Caudra installs in a disposable computer only as it starts. To run sessions in one, choose Run Caudra here when you start it."
export const NOT_FOR_LINKED_DISPOSABLE = "Caudra can't run in a disposable computer on a linked machine."
export const RUN_IN_DISPOSABLE_DETAIL = "You can then start sessions from the computer's Sessions tab, after you allow models there. Transcripts kept on this hub stay after the computer is deleted."
export const LOADING_SESSIONS = "Checking Caudra in this computer…"

export const MODEL_ACCESS = "Model access"
export const MODEL_ACCESS_DETAIL = "Requests go through this hub, which keeps your keys and counts what each one costs. A request that could go over a limit is refused before it is sent."
export const NO_ACCESS = "No models allowed yet, so sessions can't start."
export const ALLOW_MODELS = "Allow models"
export const CHANGE_ACCESS = "Change…"
export const REMOVE_ACCESS = "Remove access"
export const SAVE_ACCESS = "Save"
export const MODELS = "Models"
export const NO_CHOICES = "No model on this hub can be used here. Caudra needs a model with a known price and context window, and an account with an API key."
export const TURN_LIMITS = "Limits for one turn"
export const DAILY_LIMITS = "Limits for one day"
export const COST_LIMIT = "Cost (USD)"
export const TOKEN_LIMIT = "Tokens"
export const REQUEST_LIMIT = "Requests"
export const CONCURRENT_LIMIT = "Requests at once"
export const MORE_LIMITS = "More limits"
export const ACCESS_ENDS_TURNS = "Saving stops a session that is answering in this computer."
export const WHO_STARTS = "Who can start a turn"
export const FROM_GUEST = "You and the computer"
export const FROM_GUEST_DETAIL = "Programs in the computer can ask for a turn too, within these limits."
export const FROM_HUB = "Only you"
export const FROM_HUB_DETAIL = "Turns start only from this hub."
export const KEEPING = "Where transcripts are kept"
export const KEEP_ON_HUB = "Keep on hub"
export const KEEP_ON_HUB_DETAIL = "This hub keeps a copy you can read while the computer is off, or after it is deleted."
export const KEEP_INSIDE = "Keep inside computer"
export const KEEP_INSIDE_DETAIL = "Nothing is copied to this hub. The transcript goes when the computer does."
export const LIMIT_INVALID = "Enter a whole number of at least 1."
export const COST_INVALID = "Enter an amount above 0."
export const LIMIT_OVER_DAY = "This is more than the limit for one day."

export const NEW_SESSION = "New session"
export const NEW_SESSION_DETAIL = "Caudra works in a folder of this computer and shows its answer here."
export const START_SESSION = "Start"
export const PROMPT = "Prompt"
export const FOLDER = "Folder"
export const FOLDER_HINT = "Inside ~/workspace in the computer. Leave it empty for the workspace itself."
export const FOLDER_INVALID = "Use a folder inside the workspace, such as shop or shop/api."
export const MODEL = "Model"
export const TOOLS = "Tools"
export const READ_ONLY = "Read only"
export const READ_ONLY_DETAIL = "Caudra can read and search files, but not change them or run commands."
export const ASK_FIRST = "Ask first"
export const ASK_FIRST_DETAIL = "Caudra asks you here before it changes a file or runs a command."
export const MCP_SERVERS = "MCP servers"
export const MCP_SERVERS_DETAIL = "Caudra can use these without asking. They can change files and run programs in the computer, even in a Read only session."
export const NO_SESSIONS = "No sessions in this computer yet."
export const KEPT_INSIDE_NOTE = "Sessions kept only inside the computer are not listed."
export const ANSWERING = "Answering"
export const INCOMPLETE = "Incomplete"
export const INCOMPLETE_DETAIL = "The computer may hold newer messages. They are copied once it is connected."
export const PARTIAL_DETAIL = "Part of this stayed in the computer."
export const OLDER_SESSIONS = "Show older"
export const MORE_MESSAGES = "Show more"
export const BACK_TO_SESSIONS = "All sessions"
export const DELETE_COPY = "Delete copy…"
export const DELETE_COPY_TITLE = "Delete this hub's copy?"
export const DELETE_COPY_DETAIL = "The session stays in the computer and is no longer copied to this hub."
export const DELETE_COPY_CONFIRM = "Delete copy"
export const READ_ONLY_COPY = "This is a read-only copy. The session can continue only in the computer it ran in, while that computer is connected."
export const CONTINUE = "Send"
export const STOP_TURN = "Stop"
export const SUMMARY = "Summary of the earlier conversation"
export const REASONING = "Reasoning"
export const TOOL_CALL = "Tool"
export const TOOL_FAILED = "Failed"
export const COMPACTING = "Summarizing the conversation so it fits the model…"
export const EVENTS_CUT = "Some of the live output was left out. The transcript has the full answer."
export const APPROVAL = "Caudra asks to use a tool"
export const APPROVAL_CUT = "Only part of this call is shown."
export const ALLOW_ONCE = "Allow once"
export const ALLOW_TURN = "Allow for this turn"
export const DENY = "Deny"
export const YOU = "You"
export const CAUDRA = "Caudra"

/** Whether `computer` can run Caudra: one that keeps its disk through a restart. */
export function canRunCaudra(computer: Pick<Computer, "lifecycle">): boolean {
  const kind = kindOf(computer)
  return computer.lifecycle != null && (kind === "independent" || kind === "linked")
}

/** What the hub checks `computer` against, null on a node that does not tell its lifecycle. */
export function seenOf({ id, name, lifecycle }: Pick<Computer, "id" | "name" | "lifecycle">): SeenComputer | null {
  return lifecycle ? { id, name, boot: lifecycle.boot, revision: lifecycle.revision } : null
}

export function digestText(digest: readonly number[]): string {
  return digest.map((byte) => byte.toString(HEX).padStart(2, "0")).join("")
}

export function shortRevision(revision: string): string {
  return revision.slice(0, SHORT_REVISION)
}

/** How Caudra in a computer stands: the pill's label and tone, and what it means for the person. */
export function nodeStateText(status: NodeStatus, running: boolean, disposable = false): { label: string; tone: PillTone; detail: string | null } {
  switch (status.state) {
    case "disabled":
      return { label: "Off", tone: "muted", detail: null }
    case "connected":
      return { label: "Connected", tone: "ok", detail: null }
    case "expired":
      return { label: "Expired", tone: "warn", detail: "This computer's time is over, so Caudra no longer runs in it." }
    case "unconfirmed":
      return { label: "Not confirmed", tone: "warn", detail: "This hub has not confirmed the computer. Turn Caudra off and on again if this stays." }
    case "registered":
    case "disconnected":
      return running
        ? { label: "Not connected", tone: "warn", detail: disposable ? "Caudra is starting in the computer." : "Caudra is starting in the computer. If this stays, restart the computer." }
        : { label: "Computer stopped", tone: "muted", detail: "Start the computer to start or continue a session." }
  }
}

/** The build to install, or null while the machine that holds the computer has none this hub can use. */
export function readyBuild(builds: NodeBuilds, hub: NodeBuilds | null): number[] | null {
  return hub === null || hub.revision === builds.revision ? (builds.archives[0] ?? null) : null
}

/** Whether the computer's chosen build differs from every one its machine has for this hub. */
export function nodeOutdated(status: NodeStatus, builds: NodeBuilds | null): boolean {
  if (status.archive_sha256 === undefined || builds === null || builds.archives.length === 0) return false
  const chosen = digestText(status.archive_sha256)
  return !builds.archives.some((archive) => digestText(archive) === chosen)
}

export function missingBuildText(builds: NodeBuilds, machine: string): string {
  return `${machine} needs Caudra ${builds.version} for Linux, build ${shortRevision(builds.revision)}, to install in its computers. The download comes from ${builds.url}`
}

export function otherBuildText(machine: string): string {
  return `${machine} runs another build of Caudra than this hub. Update Caudra there, then try again.`
}

/** How the person lets this hub reach Caudra inside a computer of a linked machine. */
export function forwardCommand(hub: string, computer: string): string {
  return `caudra node --forward-computer ${hub}:${computer}`
}

export function forwardText(machine: string): string {
  return `${machine} has to allow this hub to reach Caudra in the computer. Stop caudra serve there if it runs, then start the node with this flag:`
}

export function usd(micros: number): string {
  return `$${(micros / MICROS).toFixed(2)}`
}

export interface QuotaDraft {
  cost: string
  tokens: string
  attempts: string
  concurrent: string
}

export interface AccessDraft {
  /** The keys of the chosen models: `choiceKey`. */
  chosen: ReadonlySet<string>
  parent: QuotaDraft
  daily: QuotaDraft
  initiation: Initiation
  retention: Retention
}

export type QuotaField = keyof QuotaDraft
export type LimitProblems = Record<"parent" | "daily", Partial<Record<QuotaField, string>>>

export function choiceKey({ model, account }: Pick<ModelChoice, "model" | "account">): string {
  return `${model}\n${account}`
}

const quotaDraft = ({ maximum, attempts, concurrent }: AccessQuota): QuotaDraft => ({
  cost: String(maximum.cost_micros / MICROS),
  tokens: String(maximum.tokens),
  attempts: String(attempts),
  concurrent: String(concurrent),
})

/** Limits that leave room for the largest request any of `choices` may make. */
export function suggestedLimits(choices: readonly ModelChoice[]): Pick<ModelAccess, "parent" | "daily"> {
  const largest = (of: (choice: ModelChoice) => number) => choices.reduce((most, choice) => Math.max(most, of(choice)), 0)
  const cost = Math.max(TURN_COST, 2 * largest((choice) => choice.maximum.cost_micros))
  const tokens = Math.max(TURN_TOKENS, 2 * largest((choice) => choice.maximum.tokens))
  return {
    parent: { maximum: { cost_micros: cost, tokens }, attempts: TURN_ATTEMPTS, concurrent: TURN_CONCURRENT },
    daily: { maximum: { cost_micros: Math.max(DAILY_COST, DAILY_TURNS * cost), tokens: DAILY_TURNS * tokens }, attempts: DAILY_ATTEMPTS, concurrent: DAILY_CONCURRENT },
  }
}

/** The form as it opens: what is allowed now, else suggested limits and no model chosen. */
export function accessDraft(funding: FundingView, choices: readonly ModelChoice[]): AccessDraft {
  const { access } = funding
  const limits = access ?? suggestedLimits(choices)
  return {
    chosen: new Set(access?.models.map(choiceKey)),
    parent: quotaDraft(limits.parent),
    daily: quotaDraft(limits.daily),
    initiation: access?.initiation ?? funding.default_initiation,
    retention: access?.retention ?? funding.default_retention,
  }
}

const whole = (text: string): number | null => {
  const value = Number(text)
  return text.trim() !== "" && Number.isSafeInteger(value) && value >= 1 ? value : null
}

const micros = (text: string): number | null => {
  const value = Math.round(Number(text) * MICROS)
  return text.trim() !== "" && Number.isSafeInteger(value) && value >= 1 ? value : null
}

const readQuota = (draft: QuotaDraft) => ({ cost: micros(draft.cost), tokens: whole(draft.tokens), attempts: whole(draft.attempts), concurrent: whole(draft.concurrent) })

const quotaOf = ({ cost, tokens, attempts, concurrent }: ReturnType<typeof readQuota>): AccessQuota | null =>
  cost === null || tokens === null || attempts === null || concurrent === null ? null : { maximum: { cost_micros: cost, tokens }, attempts, concurrent: Math.min(concurrent, attempts) }

const QUOTA_FIELDS: readonly QuotaField[] = ["cost", "tokens", "attempts", "concurrent"]

export function limitProblems(draft: Pick<AccessDraft, "parent" | "daily">): LimitProblems {
  const [parent, daily] = [readQuota(draft.parent), readQuota(draft.daily)]
  const problems: LimitProblems = { parent: {}, daily: {} }
  for (const field of QUOTA_FIELDS) {
    const invalid = field === "cost" ? COST_INVALID : LIMIT_INVALID
    const [one, day] = [parent[field], daily[field]]
    if (one === null) problems.parent[field] = invalid
    if (day === null) problems.daily[field] = invalid
    if (one !== null && day !== null && one > day) problems.parent[field] = LIMIT_OVER_DAY
  }
  return problems
}

/** What the form asks the hub to allow, or null while a limit is wrong or no model is chosen. A model allowed before
 * that this hub no longer offers is dropped. */
export function accessOf(draft: AccessDraft, choices: readonly ModelChoice[], before: ModelAccess | null): ModelAccess | null {
  const problems = limitProblems(draft)
  const [parent, daily] = [quotaOf(readQuota(draft.parent)), quotaOf(readQuota(draft.daily))]
  const chosen = choices.filter((choice) => draft.chosen.has(choiceKey(choice)))
  if (parent === null || daily === null || Object.keys(problems.parent).length > 0 || chosen.length === 0 || chosen.length > MAX_MODELS) return null
  const caps = new Map(before?.models.map((selection) => [choiceKey(selection), selection.output_cap]))
  return {
    initiation: draft.initiation,
    retention: draft.retention,
    models: chosen.map((choice) => ({ model: choice.model, account: choice.account, output_cap: caps.get(choiceKey(choice)) ?? choice.output_cap })),
    parent,
    daily,
  }
}

/** What is allowed in one line, such as "2 models · up to $2.00 a turn and $10.00 a day". */
export function accessSummary(access: ModelAccess): string {
  const models = access.models.length === 1 ? (access.models[0]?.model ?? "") : `${access.models.length} models`
  return `${models} · up to ${usd(access.parent.maximum.cost_micros)} a turn and ${usd(access.daily.maximum.cost_micros)} a day`
}

export function choiceDetail(choice: ModelChoice): string {
  return `${choice.account} · one request costs at most ${usd(choice.maximum.cost_micros)}`
}

/** `text` as the hub takes a folder, "." for the workspace itself, or null when it leaves the workspace. */
export function folderOf(text: string): string | null {
  const folder = text.trim().replace(/^\.\//, "").replace(/\/$/, "")
  if (folder === "" || folder === ".") return "."
  if (folder.includes("\\") || /\p{Cc}/u.test(folder)) return null
  return folder.split("/").every((part) => part !== "" && part !== "." && part !== "..") ? folder : null
}

const REFUSED: Record<string, string> = {
  busy: "Another turn is running in this session.",
  workspace: "Caudra can't use that folder. It must be inside the workspace, and no part of its path may be a symbolic link.",
  exists: "The computer already has a session with this ID.",
  mismatch: "The session in the computer doesn't match this one, so it can't continue.",
  prompt: "The computer didn't accept the prompt.",
  servers: "The computer no longer offers an MCP server you picked, so your prompt did not run. Change MCP servers, or start again if the session is new.",
  cancelled: "The turn was stopped before it started.",
  unavailable: "Caudra in the computer couldn't start the turn. Try again.",
}

const FAILED: Record<string, string> = {
  rejected: "The model provider refused the request.",
  context_overflow: "The conversation no longer fits the model.",
  model_unavailable: "The model is not available.",
  rate_limited: "The model provider limits how often this account may ask. Try again later.",
  unavailable: "The model provider is not available. Try again later.",
  unreachable: "This hub couldn't reach the model provider.",
  timeout: "The model took too long to answer.",
  refused: "This hub couldn't complete the model request.",
}

const REFUSAL_REASONS: Record<string, string> = {
  denied: "This hub refused the model request. The limits for this turn or for today may be used up. You can raise them in Model access.",
  billing: "The account at the model provider has no credit or usage left.",
  provider_auth: "The model provider didn't accept the account's key.",
}

const ENDS: Partial<Record<string, string>> = {
  max_tokens: "The answer reached the model's output limit.",
  max_turns: "The turn reached its limit of steps.",
  cancelled: "Stopped.",
  refusal: "The model declined to answer.",
}

/** How a turn that no longer runs ended, null when it simply finished. */
export function turnEndText(status: TurnStatus): { text: string; tone: "info" | "warning" | "danger" } | null {
  switch (status.state) {
    case "running":
      return null
    case "refused":
      return { text: REFUSED[status.reason] ?? "The computer refused the turn.", tone: "danger" }
    case "funding_changed":
      return { text: "Model access changed, so the turn stopped.", tone: "warning" }
    case "interrupted":
      return { text: "The computer went away. What it saved shows here once it is back.", tone: "warning" }
    case "ended": {
      const { end, failure } = status
      if (end.type === "failed") {
        const known = failure && (REFUSAL_REASONS[failure.reason ?? ""] ?? FAILED[failure.kind])
        return { text: known ?? end.message, tone: "danger" }
      }
      const text = ENDS[end.type]
      return text === undefined ? null : { text, tone: end.type === "cancelled" ? "info" : "warning" }
    }
  }
}

/** A turn as the page shows it while it runs: every event so far, and where the next look starts. */
export interface LiveTurn {
  session: string
  /** When the hub began it, which tells the turns of a session apart. Null until the hub told of it. */
  started: number | null
  /** What the person asked, which the hub's events leave out. */
  prompt: string | null
  status: TurnStatus
  events: TurnEvent[]
  asks: TurnView["asks"]
  next: number
  revision: number
}

/** The turn of `session` before the hub told of it. */
export function unseenTurn(session: string, prompt: string | null = null): LiveTurn {
  return { session, started: null, prompt, status: { state: "running" }, events: [], asks: [], next: 0, revision: 0 }
}

/** `turn` with the events `view` adds, or the other turn that `view` tells of from its start. */
export function withView(turn: LiveTurn, view: TurnView): LiveTurn {
  const same = turn.started === null || turn.started === view.started_ms
  const before = same ? turn : unseenTurn(turn.session)
  return { ...before, started: view.started_ms, status: view.status, asks: view.asks, events: [...before.events, ...view.events], next: view.next, revision: view.revision }
}

export type LiveBlock = { kind: "text"; text: string } | { kind: "tool"; id: string; name: string; state: "running" | "done" | "failed" } | { kind: "note"; text: string }

/** The events as blocks to show: text joined, each tool once with how it stands. */
export function liveBlocks(events: readonly TurnEvent[]): LiveBlock[] {
  const blocks: LiveBlock[] = []
  for (const event of events) {
    const last = blocks.at(-1)
    switch (event.type) {
      case "text":
        if (last?.kind === "text") blocks[blocks.length - 1] = { kind: "text", text: last.text + event.text }
        else blocks.push({ kind: "text", text: event.text })
        break
      case "tool_started":
        blocks.push({ kind: "tool", id: event.id, name: event.name, state: "running" })
        break
      case "tool_finished": {
        const at = blocks.findIndex((block) => block.kind === "tool" && block.id === event.id)
        const block: LiveBlock = { kind: "tool", id: event.id, name: event.name, state: event.failed ? "failed" : "done" }
        if (at === -1) blocks.push(block)
        else blocks[at] = block
        break
      }
      case "compacting":
        blocks.push({ kind: "note", text: COMPACTING })
        break
      case "truncated":
        blocks.push({ kind: "note", text: EVENTS_CUT })
        break
      case "asked":
      case "settled":
        break
    }
  }
  return blocks
}

export type TranscriptBlock =
  | { kind: "user" | "assistant" | "summary" | "reasoning"; id: string; text: string; partial: boolean }
  | { kind: "tool"; id: string; name: string; output: string | null; failed: boolean; partial: boolean }

/** The items a reader sees: each one that nothing replaced, a tool's result with its call. */
export function transcriptBlocks(items: readonly SessionItem[]): TranscriptBlock[] {
  const replaced = new Set(items.map((item) => item.supersedes).filter((id) => id !== null))
  const calls = new Map<string, Extract<TranscriptBlock, { kind: "tool" }>>()
  const blocks: TranscriptBlock[] = []
  for (const { id, content, partial } of items) {
    if (replaced.has(id)) continue
    if ("user" in content) blocks.push({ kind: "user", id, text: content.user.text, partial })
    else if ("assistant" in content) blocks.push({ kind: content.assistant.summary ? "summary" : "assistant", id, text: content.assistant.text, partial })
    else if ("reasoning" in content) blocks.push({ kind: "reasoning", id, text: content.reasoning.text, partial })
    else if ("tool_call" in content) {
      const call = { kind: "tool" as const, id, name: content.tool_call.name, output: null, failed: false, partial }
      calls.set(content.tool_call.call_id, call)
      blocks.push(call)
    } else {
      const { call_id, text, is_error } = content.tool_result
      const call = calls.get(call_id)
      if (call) Object.assign(call, { output: text, failed: is_error, partial: call.partial || partial })
      else blocks.push({ kind: "tool", id, name: TOOL_CALL, output: text, failed: is_error, partial })
    }
  }
  return blocks
}

/** What a session shows while the hub's copy may hold part of the turn it also streams. */
export interface JoinedTurn {
  blocks: TranscriptBlock[]
  /** The prompt, while the copy does not hold it. */
  prompt: string | null
  live: LiveBlock[]
}

/** `blocks` of the hub's copy with `turn` after them, without what both hold. Once `copied`, the copy holds the whole
 * turn and shows alone. */
export function joinTurn(blocks: TranscriptBlock[], turn: LiveTurn | null, copied: boolean): JoinedTurn {
  if (turn === null || copied) return { blocks, prompt: null, live: [] }
  const live = liveBlocks(turn.events)
  const streamed = live.map((block) => (block.kind === "text" ? block.text : "")).join("")
  const asked = blocks.findLastIndex((block) => block.kind === "user")
  const last = blocks[asked]
  const same = last?.kind === "user" && (turn.prompt === null || last.text === turn.prompt)
  const held = same && blocks.slice(asked + 1).every((block) => block.kind !== "assistant" || streamed.includes(block.text))
  return held ? { blocks: blocks.slice(0, asked + 1), prompt: null, live } : { blocks, prompt: turn.prompt, live }
}

export function turnsText(turns: number): string {
  return turns === 1 ? "1 turn" : `${turns} turns`
}

/** Where a session runs, such as "Runs in dev on Mac mini". */
export function placeText(computer: string, machine: string): string {
  return `Runs in ${computer} on ${machine}`
}
