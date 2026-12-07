import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode, NodeInstance, NodePolicy } from "@/nodes/api"
import type { AppState } from "@/store"

export const AMBIGUOUS_INSTANCE = "More than one instance admits this request. Select an instance"
export const NO_INSTANCE = "No linked instance admits this request"
export const NEW_SESSIONS_OFF = "this machine lets a hub reach only the sessions it already runs, since its link limits turn new sessions off"
export const SESSION_NOT_SERVED = "session is not served by this process"
export const OUTSIDE_ROOTS = "is outside the directories this machine lets a hub reach"
export const OUTSIDE_START_ROOTS = "is outside every root its link limits let a hub start sessions in"
const PROCESS_LABELS = { tui: "TUI", headless: "Headless node", server: "Server" }

export interface InstanceTarget {
  node: NodeId
  instance?: string
}

export function instanceKey(node: NodeId, instance?: string): string {
  return instance === undefined ? node : `${node}/${instance}`
}

export function instancePath(path: string, instance?: string): string {
  if (instance === undefined) return path
  const split = path.indexOf("?")
  const query = new URLSearchParams(split < 0 ? "" : path.slice(split + 1))
  query.set("instance", instance)
  return `${split < 0 ? path : path.slice(0, split)}?${query}`
}

export function sessionTarget(state: Pick<AppState, "sessions">, sessionId: string | null): InstanceTarget {
  const session = sessionId === null ? undefined : state.sessions[sessionId]
  return { node: nodeOf(session), instance: session?.instance }
}

export function soleInstance(node: LinkedNode | undefined, instance?: string): NodeInstance | undefined {
  if (instance !== undefined) return node?.instances.find((candidate) => candidate.instance === instance)
  return node?.instances.length === 1 ? node.instances[0] : undefined
}

export function instancePolicy(node: LinkedNode | undefined, instance?: string): NodePolicy | null {
  return soleInstance(node, instance)?.policy ?? null
}

function components(path: string, windows: boolean): string[] | null {
  const separator = windows ? /[\\/]/ : /\//
  const drive = windows && path[1] === ":"
  if (!separator.test(path[0] ?? "") && !(drive && separator.test(path[2] ?? ""))) return null
  const prefix = windows && path.startsWith("\\\\") ? 2 : Number(drive)
  const parts: string[] = []
  for (const part of path.split(separator)) {
    if (part === "" || part === ".") continue
    if (part === "..") {
      if (parts.length > prefix) parts.pop()
    } else parts.push(part)
  }
  return parts
}

export function withinRoot(path: string, root: string): boolean {
  const windows = root.startsWith("\\\\") || root[1] === ":"
  const child = components(path, windows)
  const parent = components(root, windows)
  return child !== null && parent !== null && parent.every((part, index) => child[index] === part)
}

export interface InstanceRequest {
  instance?: string
  cwd?: string
  newSession?: boolean
  service?: string
  savedSession?: boolean
  http?: boolean
}

function refusal({ policy, process_kind }: NodeInstance, request: InstanceRequest): string | null {
  if (request.savedSession && process_kind === "tui") return SESSION_NOT_SERVED
  if (policy.paused) return "Remote control is paused"
  if (request.service !== undefined && !policy.services.includes(request.service)) {
    return `This machine does not serve it to hubs: its link limits leave out ${request.service}`
  }
  const cwd = request.cwd
  if (request.newSession) {
    if (!policy.allow_new_sessions) return NEW_SESSIONS_OFF
    if (cwd === undefined) return "Choose the new session's directory"
  }
  if (cwd !== undefined && !policy.roots.some((root) => withinRoot(cwd, root))) {
    if (request.service === "terminal") return `cwd ${cwd} ${OUTSIDE_ROOTS}`
    return request.http ? `${cwd} ${OUTSIDE_ROOTS}` : `${cwd} ${OUTSIDE_START_ROOTS}`
  }
  return null
}

export function chooseInstance(node: LinkedNode | undefined, request: InstanceRequest = {}): string {
  if (request.instance !== undefined) return request.instance
  const candidates = node?.instances.map((instance) => ({ instance, reason: refusal(instance, request) })) ?? []
  const admitted = candidates.filter(({ reason }) => reason === null)
  if (admitted.length === 0) {
    const reasons = candidates.map(({ instance, reason }) => candidates.length === 1 ? reason : `${PROCESS_LABELS[instance.process_kind]} (PID ${instance.pid}): ${reason}`)
    throw new Error(reasons.join("; ") || NO_INSTANCE)
  }
  const chosen = admitted.length === 1 ? admitted[0]!.instance : request.http && !request.newSession ? machineInstance(admitted.map(({ instance }) => instance)) : undefined
  if (chosen === undefined) throw new Error(AMBIGUOUS_INSTANCE)
  return chosen.instance
}

/** Of several processes that admit a request reaching the machine, the one the hub picks too: its headless node, else the one linked longest. */
function machineInstance(admitted: NodeInstance[]): NodeInstance | undefined {
  const headless = admitted.filter(({ process_kind }) => process_kind === "headless")
  const oldest = Math.min(...admitted.map(({ linked_at }) => linked_at))
  const preferred = headless.length > 0 ? headless : admitted.filter(({ linked_at }) => linked_at === oldest)
  return preferred.length === 1 ? preferred[0] : undefined
}

export function selectTarget(state: Pick<AppState, "nodeListing">, node: NodeId, request: InstanceRequest = {}): InstanceTarget {
  if (node === SELF_NODE) return { node }
  const listed = state.nodeListing?.kind === "listed" ? state.nodeListing.nodes.find((candidate) => candidate.id === node) : undefined
  return { node, instance: chooseInstance(listed, request) }
}
