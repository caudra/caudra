import type { Project } from "@/projects/api"
import type { BrowserStatus, Capture, CaptureKind, InstallProgress, ServerMessage, Tab } from "@/browser/schema"
import { within } from "@/lib/paths"
import type { Transfer } from "#web/components/surfaces/transfer-progress-model"
import { formatBytes } from "#web/lib/bytes"

export const INCOGNITO = "Incognito"
const BLOCKED_COUNT_CAP = 999

const SEPARATOR = " · "
const MS_PER_SECOND = 1000
const PERCENT = 100
export const RECORDING = "Recording…"
export const WRITING = "Writing the file…"
export const CAPTURE_KINDS: Record<CaptureKind, string> = {
  har: "HAR",
  body: "Response body",
  cpu: "CPU profile",
  trace: "Trace",
  heap_sampling: "Heap sampling",
  heap_snapshot: "Heap snapshot",
  coverage: "Coverage",
}
type Emulating = NonNullable<Tab["emulating"]>
type Preset = NonNullable<NonNullable<Emulating["network"]>["preset"]>
const PRESETS: Record<Preset, string> = { "slow-3g": "Slow 3G", "fast-3g": "Fast 3G", offline: "Offline" }
export const THROTTLED_NETWORK = "Throttled network"
export const CACHE_OFF = "Cache off"

export const RESOLVING_BROWSER = "Finding the current Chrome for Testing release"
export const DOWNLOADING_BROWSER = "Downloading Chrome for Testing"
export const UNPACKING_BROWSER = "Unpacking the browser"

export function selectedProject(
  projects: Project[] | null,
  session: string | null,
  cwd: string | null
) {
  const contains = (root: string) => cwd !== null && within(root, cwd)
  return (
    projects?.find(
      (project) =>
        session &&
        [project.sessions, ...(project.worktrees?.map((tree) => tree.sessions) ?? [])].some(
          (sessions) => sessions.some((item) => item.id === session)
        )
    ) ??
    projects
      ?.filter(
        (project) =>
          contains(project.root) || project.worktrees?.some((tree) => contains(tree.root))
      )
      .sort((a, b) => b.root.length - a.root.length)[0] ??
    null
  )
}

type DownloadMessage = Extract<ServerMessage, { type: "download" }>
/** A download of the project, with where a finished one lies on the server. */
export type BrowserDownload = DownloadMessage["download"] & { path?: string }
const MAX_DOWNLOADS = 30

/** The downloads once `message` arrives, newest last, and whether it finished one the list showed
 * under way. A download the server deleted leaves the list. */
export function receivedDownload(items: BrowserDownload[], { download, path }: DownloadMessage) {
  const before = items.find((item) => item.guid === download.guid)
  const others = items.filter((item) => item.guid !== download.guid)
  return {
    items: download.state === "deleted" ? others : [...others, { ...download, path }].slice(-MAX_DOWNLOADS),
    finished: before?.state === "inProgress" && download.state === "completed",
  }
}

/** The toolbar's short count of the requests the filter lists blocked on the shown page. */
export function blockedLabel(blocked: number) {
  return `${blocked > BLOCKED_COUNT_CAP ? `${BLOCKED_COUNT_CAP}+` : blocked} blocked`
}

export function installing(progress: InstallProgress) {
  return installTitle(progress) !== null
}

/** What an install under way does now, or null once it is not under way. */
export function installTitle(progress: InstallProgress): string | null {
  switch (progress.state) {
    case "resolving":
      return RESOLVING_BROWSER
    case "downloading":
      return DOWNLOADING_BROWSER
    case "unpacking":
      return UNPACKING_BROWSER
    default:
      return null
  }
}

/** The bytes an install moves while it downloads, and null in its other phases. */
export function installTransfer(progress: InstallProgress): Transfer | null {
  if (progress.state !== "downloading") return null
  return { key: progress.state, done: progress.received, total: progress.total, bytesPerSecond: null, secondsLeft: null }
}

/** Whether a viewer may start the browser: one is installed and its sandbox does not refuse. */
export function startable(status: BrowserStatus | null) {
  return !!status?.executable && !status.refused
}


/** The value at `path` in `value`, a summary the page's data fills, an index for a list. */
function valueAt(value: unknown, path: string[]): unknown {
  return path.reduce<unknown>((at, key) => (at !== null && typeof at === "object" ? (at as Record<string, unknown>)[key] : undefined), value)
}

function numberAt(value: unknown, ...path: string[]): number | null {
  const found = valueAt(value, path)
  return typeof found === "number" && Number.isFinite(found) ? found : null
}

function textAt(value: unknown, ...path: string[]): string | null {
  const found = valueAt(value, path)
  return typeof found === "string" && found ? found : null
}

function duration(ms: number) {
  return ms < MS_PER_SECOND ? `${Math.round(ms)} ms` : `${(ms / MS_PER_SECOND).toFixed(1)} s`
}

function count(value: number, one: string, many: string) {
  return `${value} ${value === 1 ? one : many}`
}

/** What a capture found, in one line: the parts its summary holds, any it lacks left out. */
function foundParts(kind: CaptureKind, summary: unknown): (string | null)[] {
  const n = (...path: string[]) => numberAt(summary, ...path)
  const each = (value: number | null, line: (value: number) => string) => (value === null ? null : line(value))
  switch (kind) {
    case "har":
      return [each(n("entries"), (entries) => count(entries, "request", "requests"))]
    case "body":
      return [each(n("bytes"), formatBytes), textAt(summary, "mime")]
    case "cpu": {
      const top = textAt(summary, "self", "0", "function")
      return [each(n("duration_ms"), duration), top && `top: ${top}`]
    }
    case "trace":
      return [
        each(n("long_tasks", "count"), (tasks) => count(tasks, "long task", "long tasks")),
        each(n("vitals", "lcp", "ms"), (lcp) => `LCP ${duration(lcp)}`),
      ]
    case "heap_snapshot":
      return [each(n("nodes"), (nodes) => count(nodes, "node", "nodes")), each(n("self_bytes"), formatBytes)]
    case "heap_sampling":
      return [each(n("total_bytes"), (bytes) => `${formatBytes(bytes)} sampled`)]
    case "coverage":
      return [
        each(n("js", "used_pct"), (used) => `${Math.round(PERCENT - used)}% of JS unused`),
        each(n("css", "used_pct"), (used) => `${Math.round(PERCENT - used)}% of CSS unused`),
      ]
  }
}

/** How `capture` stands in one line: what a ready one found, or why one ended without a file. */
export function captureLine(capture: Capture): string {
  switch (capture.state) {
    case "recording":
      return RECORDING
    case "finishing":
      return WRITING
    case "failed":
    case "cancelled":
      return capture.reason
    case "ready":
      return foundParts(capture.kind, capture.summary).filter((part) => part !== null).join(SEPARATOR)
  }
}

/** What the agent emulates on a tab, such as "Slow 3G · CPU 4× · Cache off". */
export function emulationLabel(emulating: Emulating): string {
  const { network, cpu, cache } = emulating
  return [
    network && (network.preset ? PRESETS[network.preset] : THROTTLED_NETWORK),
    cpu !== null && `CPU ${cpu}×`,
    cache === "disabled" && CACHE_OFF,
  ]
    .filter((part) => typeof part === "string")
    .join(SEPARATOR)
}

export function routesLabel(routes: number) {
  return count(routes, "route", "routes")
}
