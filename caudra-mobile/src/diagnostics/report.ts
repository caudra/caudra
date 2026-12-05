import type { ConnectionFailure } from "@/connection/diagnosis"
import type { Connection } from "@/store"
import type { PushFailure, PushStatus } from "~/push/registration"
import type { ProbeOutcomes } from "~/servers/address"

const REDACTED = "[redacted]"
const REPORT_INDENT = 2
/** Free text keeps at most this much, so an error that quotes a whole answer cannot carry it out. */
const TEXT_LIMIT = 300
/** What could name a place, a person or a secret in free text, most specific first. */
const SENSITIVE_PATTERNS = [
  /\b[a-z][a-z\d+.-]*:\/\/[^\s"'<>]*/gi,
  /[\w.+-]+@[\w-]+(?:\.[\w-]+)*/g,
  /\b(?:[a-z\d](?:[a-z\d-]*[a-z\d])?\.)+[a-z]{2,}\b/gi,
  /\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b/g,
  /\[?\b(?:[\da-f]{0,4}:){2,7}[\da-f]{0,4}\b\]?/gi,
  /(?:~|\B)\/[\w.@~-]+(?:\/[\w.@~-]*)*/g,
  /\b(?=[\w-]*\d)[\w-]{16,}\b/g,
]

export type PushKind = "fcm" | "unifiedpush" | "apns"

export interface AppFacts {
  version: string | null
  build: string | null
  variant: string | null
  os: string
  osVersion: string
}

export interface DeviceFacts {
  notificationsAllowed: boolean
  distributor: PushKind | null
  promotion: string
  followTurns: boolean
  countsOnly: boolean
}

export interface ServerFacts {
  /** Read only to redact: the report names the server by its place in the list. */
  name: string
  id: string
  urls: readonly string[]
  /** The device token and the pairing, never reported, redacted wherever they appear. */
  secrets: readonly (string | null)[]
  version: string | null
  features: readonly string[]
  connection: Connection
  failure: ConnectionFailure | null
  probes: ProbeOutcomes
  pairing: "none" | "paired" | "unreadable"
  /** The push error by kind only: its message may name a person, a path or a host that no pattern catches. */
  push: { enabled: boolean | null; status: PushStatus; error: PushFailure | null; lastAccepted: string | null }
  /** Counted only: each names a session. */
  follows: readonly unknown[]
  pendingUnfollows: readonly unknown[]
  /** Counted only: each holds a prompt. */
  outbox: readonly unknown[]
}

export interface DiagnosticsInput {
  createdAt: string
  app: AppFacts
  device: DeviceFacts
  servers: readonly ServerFacts[]
}

/** The stable name a server gets in one report. */
export function serverLabel(index: number): string {
  return `server ${index + 1}`
}

function escaped(text: string): RegExp {
  return new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "g")
}

/** Hosts and origins of `urls`, which free text may quote without the scheme. */
function places(urls: readonly string[]): string[] {
  return urls.flatMap((url) => {
    try {
      const parsed = new URL(url)
      return [url, parsed.origin, parsed.host, parsed.hostname]
    } catch {
      return [url]
    }
  })
}

/** Replaces every known secret, then whatever looks like a network address, a path, an email address or a token. */
function redactor(servers: readonly ServerFacts[]): (text: string) => string {
  const known = servers.flatMap((server, index) => [
    ...[server.id, ...places(server.urls), ...server.secrets].filter((value): value is string => !!value).map((value) => ({ value, placeholder: REDACTED })),
    { value: server.name, placeholder: serverLabel(index) },
  ])
    .filter(({ value }) => value.trim() !== "")
    .toSorted((first, second) => second.value.length - first.value.length)
  return (text) => {
    let result = text
    for (const { value, placeholder } of known) result = result.replace(escaped(value), placeholder)
    for (const pattern of SENSITIVE_PATTERNS) result = result.replace(pattern, REDACTED)
    return result.slice(0, TEXT_LIMIT)
  }
}

/** A redacted report to share: no prompt, title, session, token, address, path or name leaves the phone in it. */
export function diagnosticsReport(input: DiagnosticsInput): string {
  const redact = redactor(input.servers)
  const optional = (text: string | null) => (text === null ? null : redact(text))
  const report = {
    createdAt: input.createdAt,
    app: { version: optional(input.app.version), build: optional(input.app.build), variant: optional(input.app.variant), os: input.app.os, osVersion: redact(input.app.osVersion) },
    device: input.device,
    servers: input.servers.map((server, index) => ({
      server: serverLabel(index),
      version: optional(server.version),
      features: server.features.map(redact),
      connection: server.connection,
      failure: server.failure,
      probes: server.probes,
      pairing: server.pairing,
      push: server.push,
      liveCards: { following: server.follows.length, unfollowsQueued: server.pendingUnfollows.length },
      outbox: server.outbox.length,
    })),
  }
  return JSON.stringify(report, null, REPORT_INDENT)
}
