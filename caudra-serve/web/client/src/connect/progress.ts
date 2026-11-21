import { LABEL_PENDING, LABEL_PENDING_STATUS, SUSPENDED_LABEL, transportLine, type ConnectAction, type ConnectStatus } from "@/connect/api"

export const REFRESH_MS = 5_000
/** How often the status is read while connect is on its way up, so each step shows as it happens. */
export const STARTING_REFRESH_MS = 1_500
export const LOADING_LABEL = "Loading…"
export const CONNECTING_LABEL = "Connecting"
export const STEP_LABELS = {
  register: "Register with the relay",
  tunnel: "Open the tunnel",
  address: "Get a public address",
  certificate: "Get an HTTPS certificate",
  online: "Reachable from anywhere",
} as const
export const STEP_STATES = {
  done: "Done",
  active: "In progress",
  pending: "Not started",
  waiting: "Waiting",
  error: "Failed",
} as const

export type StepId = keyof typeof STEP_LABELS
export type StepState = keyof typeof STEP_STATES
export type ConnectPhase = "loading" | "unavailable" | "off" | "suspended" | "starting" | "online" | "error"

export interface ConnectStep {
  id: StepId
  state: StepState
  /** What the step waits on or why it failed, when the status says. */
  detail: string | null
}

export interface ConnectProgress {
  phase: ConnectPhase
  label: string
  /** Empty while connect is not trying to come up. */
  steps: ConnectStep[]
  /** Whether a browser can open the address now. It cannot before the certificate arrives, or while a foreign certificate for its name exists. */
  browsable: boolean
}

export function connectLabel(status: ConnectStatus, now: number): string {
  if (status.suspended) return SUSPENDED_LABEL
  if (status.state === "unavailable") return "Off"
  if (status.state === "off") return "Off"
  if (failed(status)) return "Error"
  if (status.state === "registering") return "Registering"
  if (status.label_pending) return LABEL_PENDING_STATUS
  if (status.state !== "online") return CONNECTING_LABEL
  return certified(status, now) ? "Online" : "Waiting for certificate"
}

function certified(status: ConnectStatus, now: number): boolean {
  return status.certificate_valid_until !== null && status.certificate_valid_until > now
}

function failed(status: ConnectStatus): boolean {
  return status.tunnel_error !== null || status.certificate_error !== null
}

function reachable(status: ConnectStatus, now: number): boolean {
  return status.state === "online" && certified(status, now) && !status.label_pending && !failed(status)
}

function steps(status: ConnectStatus, now: number): ConnectStep[] {
  const registering = status.state === "registering" || status.state === "off"
  const tunnelError = status.tunnel_error
  const online = status.state === "online"
  return [
    {
      id: "register",
      state: registering ? (tunnelError && status.state === "registering" ? "error" : "active") : "done",
      detail: status.state === "registering" ? tunnelError : null,
    },
    {
      id: "tunnel",
      state: registering ? "pending" : tunnelError ? "error" : online ? "done" : "active",
      detail: registering ? null : tunnelError ?? (online ? transportLine(status) : null),
    },
    {
      id: "address",
      state: status.label_pending ? "waiting" : status.host ? "done" : "pending",
      detail: status.label_pending ? LABEL_PENDING : null,
    },
    {
      id: "certificate",
      state: status.certificate_error ? "error" : certified(status, now) ? "done" : online ? "active" : "pending",
      detail: status.certificate_error,
    },
    { id: "online", state: reachable(status, now) ? "done" : "pending", detail: null },
  ]
}

/** Where connect stands, as a phase, a label, and the steps it takes to come up. Each step reads the status as it is now, so a certificate stays done while the tunnel reconnects. */
export function connectProgress(status: ConnectStatus | null, busy: ConnectAction | null, now: number): ConnectProgress {
  if (status === null) return { phase: "loading", label: LOADING_LABEL, steps: [], browsable: false }
  const label = connectLabel(status, now)
  if (status.suspended) return { phase: "suspended", label, steps: [], browsable: false }
  if (status.state === "unavailable") return { phase: "unavailable", label, steps: [], browsable: false }
  const enabling = busy === "enable" && status.state === "off"
  if (status.state === "off" && !enabling) return { phase: "off", label, steps: [], browsable: false }
  const phase: ConnectPhase = failed(status) ? "error" : reachable(status, now) ? "online" : "starting"
  return {
    phase,
    label: enabling ? CONNECTING_LABEL : label,
    steps: steps(status, now),
    browsable: phase === "online" && status.host !== null && status.transparency.foreign.length === 0,
  }
}

/** How long to wait before reading the status again: shorter while connect comes up or retries a failed start. */
export function connectRefreshMs(status: ConnectStatus | null, phase: ConnectPhase): number {
  const coming = phase === "starting" || (phase === "error" && (status?.state === "registering" || status?.state === "connecting"))
  return coming ? STARTING_REFRESH_MS : REFRESH_MS
}
