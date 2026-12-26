import { z } from "zod"

import type { Failure } from "@/chat/machine/messages"
import { Refused, signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const SESSION_HOSTS_PATH = "/api/session-hosts"
/** A server without session hosts answers no such route. */
const NOT_FOUND = 404
/** The server's refusal of a load whose session host was stopped by hand,
 * which no reconnect starts again. */
export const HOST_STOPPED_CODE = -32600
export const HOST_STOPPED_MESSAGE = "Session host stopped. Start the host to continue."

export const SESSION_HOSTS = "Session hosts"
export const SESSION_HOSTS_DETAIL = "Hosts keep local chats running across server restarts. Reopening or reloading a chat starts its stopped host. Restart a running host to use this server's build."
export const SESSION_HOSTS_OFF = "Automatic hosting is off. To host local chats you start or resume, set session_holders = true under [serve] in the global caudra.toml and restart the server."
export const NO_SESSION_HOSTS = "No session hosts are running."
export const SESSION_HOSTS_FAILED = "Could not list the session hosts."
export const START_HOST = "Start host"
export const STOP_HOST = "Stop host"
export const RESTART_HOST = "Restart host"
export const RESTART_IDLE = "Restart idle hosts"
export const STOP_IDLE = "Stop idle hosts"
const RUNNING_BUSY = "Running, busy"
export const OLDER_BUILD = "Older build"
export const STOPPED_TITLE = "Session host stopped"
export const STOPPED_DETAIL = "The chat is saved, and your draft stays here. Start the host to continue."
export const HOST_DONE = "Done"
export const FORCE_HOST_DETAIL = "This cancels the session's running turn, subagents, shell commands, and queued prompts. The saved chat stays."
export const FORCE_HOST: Record<ForcedHostAction, { title: string; confirm: string }> = {
  stop: { title: "Stop the busy host?", confirm: "Stop anyway" },
  restart: { title: "Restart the busy host?", confirm: "Restart anyway" },
}
export const NO_HOSTS_ACTED = "No hosts to change."

const stateSchema = z.enum(["running", "stopped", "sleeping", "unavailable"])
const hostSchema = z.object({
  session: z.string(),
  state: stateSchema,
  busy: z.boolean(),
  pid: z.number().int().optional(),
  build: z.string().optional(),
  version: z.string().optional(),
  generation: z.string().optional(),
})
const listingSchema = z.object({ enabled: z.boolean(), build: z.string(), hosts: z.array(hostSchema) })
const resultsSchema = z.object({ results: z.array(z.object({ session: z.string(), error: z.string().optional() })) })

export type HostState = z.infer<typeof stateSchema>
export type SessionHost = z.infer<typeof hostSchema>
export type SessionHosts = z.infer<typeof listingSchema>
export type HostResult = z.infer<typeof resultsSchema>["results"][number]
export type HostAction = "start" | "stop" | "restart"
/** An action that cancels the work of a busy host, which the user confirms first. */
export type ForcedHostAction = Exclude<HostAction, "start">
/** One host by its session, or with `idle` every idle one. */
export type HostRequest = { action: HostAction; session: string; force?: boolean } | { action: ForcedHostAction; idle: true }

export const HOST_STATES: Record<HostState, string> = {
  running: "Running",
  stopped: "Stopped",
  sleeping: "Sleeping",
  unavailable: "Unavailable",
}

export const HOST_ACTIONS: Record<HostAction, string> = { start: START_HOST, stop: STOP_HOST, restart: RESTART_HOST }
export const HOST_ACTED: Record<HostAction, string> = { start: "Host started", stop: "Host stopped", restart: "Host restarted" }

export interface SessionHostsApi {
  /** Null when the server runs no session hosts at all. */
  list: () => Promise<SessionHosts | null>
  act: (request: HostRequest) => Promise<HostResult[]>
}

export function sessionHostsApi(fetch: Fetch, storage: TokenStorage): SessionHostsApi {
  const send = signedIn(fetch, storage)
  return {
    list: async () => {
      try {
        return listingSchema.parse(await (await send(SESSION_HOSTS_PATH)).json())
      } catch (error) {
        if (error instanceof Refused && error.status === NOT_FOUND) return null
        throw error
      }
    },
    act: async (request) => {
      const response = await send(SESSION_HOSTS_PATH, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request) })
      return resultsSchema.parse(await response.json()).results
    },
  }
}

/** Whether the server refused a load because its session host was stopped by hand. */
export function hostStopped(error: Failure): boolean {
  return error.code === HOST_STOPPED_CODE && error.message.includes(HOST_STOPPED_MESSAGE)
}

/** Whether a page should offer session hosts at all: the server runs them, or some still run from before. */
export function hostsShown(listing: SessionHosts | null): boolean {
  return listing !== null && (listing.enabled || listing.hosts.length > 0)
}

/** Whether `host` runs another build than the server's own, as after a rebuild of the same version. */
export function olderBuild(listing: SessionHosts, host: SessionHost): boolean {
  return host.build !== undefined && host.build !== listing.build
}

export function serverBuild(listing: SessionHosts): string {
  return `This server runs build ${listing.build}.`
}

/** The host's version, build and process, or null where it names none. */
export function hostDetails(host: SessionHost): string | null {
  const parts = [host.version, host.build && `build ${host.build}`, host.pid === undefined ? undefined : `pid ${host.pid}`].filter((part) => part !== undefined && part !== "")
  return parts.length === 0 ? null : parts.join(" · ")
}

export function hostLabel(host: SessionHost): string {
  return host.busy && host.state === "running" ? RUNNING_BUSY : HOST_STATES[host.state]
}

/** What a host's actions may do now, given its state. Start wakes any host
 * not running; stop and restart need a running one. */
export function hostActions(host: SessionHost | null): Record<HostAction, boolean> {
  const running = host?.state === "running"
  return { start: !running, stop: running, restart: running }
}

/** `action` when it would cancel `host`'s work, or null when it can go ahead. */
export function forcedHostAction(host: SessionHost | null, action: HostAction): ForcedHostAction | null {
  return host?.busy === true && action !== "start" ? action : null
}
