import { Refused } from "@/lib/api"
import { LINK_SERVICES, type LinkLimits, type LinkService, type PermissionMode } from "@/limits/api"
import type { Management } from "@/nodes/fleet"

const STALE_STATUS = 412
const INVALID_STATUS = 422

/** A key the form leaves at every process's default. */
export const DEFAULT = "default"
export const LIMITS_DETAIL =
  "What every hub may use on this machine. Each running Caudra process applies a change without a restart."
export const LIMITS_SAVED = "Saved. Each running process applies the new limits."
export const LIMITS_NOT_APPLIED =
  "Saved, but the node could not read them back, so its hubs reach nothing there until it can. Check the node's log."
export const MANAGED_ELSEWHERE_LIMITS = "Another hub manages this machine and sets its link limits, so they cannot be changed here."
export const DEFAULT_ROOTS = "Leave empty for the directory each process starts in."
export const STALE_LIMITS = "The link limits changed on the node since this page read them, so nothing was saved. Reload them and make the change again."
/** Why a node's link limits are not editable here, by how far this hub manages it. */
export const READ_ONLY_LIMITS: Record<Exclude<Management, "managed">, string> = {
  operational: "Another hub manages this node and sets its link limits. Each process below shows the limits it holds.",
  opted_out: "This node keeps its own link limits, which its owner changes with caudra link limits. Each process below shows the limits it holds.",
}

/** The form's copy of the limits a party sets. */
export interface LimitsDraft {
  /** One directory per line. */
  roots: string
  newSessions: typeof DEFAULT | "allowed" | "refused"
  mode: typeof DEFAULT | PermissionMode
  services: readonly LinkService[]
}

/** Why a save did not happen. */
export type LimitsFailure = { kind: "stale" | "invalid" | "failed"; message: string }

export function draftOf(limits: LinkLimits): LimitsDraft {
  return {
    roots: (limits.roots ?? []).join("\n"),
    newSessions: limits.allow_new_sessions === null ? DEFAULT : limits.allow_new_sessions ? "allowed" : "refused",
    mode: limits.max_permission_mode ?? DEFAULT,
    services: limits.services ?? LINK_SERVICES,
  }
}

/** The limits `draft` sets. Every service checked leaves the key at its default, which is every service. */
export function limitsOf(draft: LimitsDraft): LinkLimits {
  const roots = draft.roots.split("\n").map((root) => root.trim()).filter((root) => root !== "")
  return {
    roots: roots.length === 0 ? null : roots,
    allow_new_sessions: draft.newSessions === DEFAULT ? null : draft.newSessions === "allowed",
    max_permission_mode: draft.mode === DEFAULT ? null : draft.mode,
    services: LINK_SERVICES.every((service) => draft.services.includes(service)) ? null : LINK_SERVICES.filter((service) => draft.services.includes(service)),
  }
}

export function sameLimits(left: LinkLimits, right: LinkLimits): boolean {
  return JSON.stringify(left) === JSON.stringify(right)
}

export function limitsFailure(error: unknown): LimitsFailure {
  if (!(error instanceof Refused)) return { kind: "failed", message: error instanceof Error ? error.message : String(error) }
  if (error.status === STALE_STATUS) return { kind: "stale", message: STALE_LIMITS }
  if (error.status === INVALID_STATUS) return { kind: "invalid", message: error.message }
  return { kind: "failed", message: error.message }
}
