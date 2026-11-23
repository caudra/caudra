import { z } from "zod"
import { bestFailure, transportFailure, type ConnectionFailure } from "@/connection/diagnosis"
import { directViaSchema } from "@/lib/route"

export const ADDRESSES_PATH = "/api/addresses"
/** How long a direct or Tailscale address, or the one that last worked, has to answer. */
export const NEARBY_PROBE_MS = 3000
/** How long the `caudra connect` address has to answer through its relay. */
export const CONNECT_PROBE_MS = 10_000
/** The domain whose names are `caudra connect` addresses, which its relay serves. */
export const CONNECT_DOMAIN = ".d.caudra.net"

const ADDRESS_KINDS = ["direct", "tailscale", "connect"] as const
const PROBE_ORDER: Record<AddressKind, number> = { direct: 0, tailscale: 1, connect: 2 }

export type AddressKind = (typeof ADDRESS_KINDS)[number]

/** How the last probe of an address of some kind ended: it answered, or why it did not. */
export type ProbeOutcome = "answered" | ConnectionFailure
export type ProbeOutcomes = Partial<Record<AddressKind, ProbeOutcome>>

/** Where the app reaches a server: an origin such as `http://192.168.1.20:22837`. */
export interface Address {
  kind: AddressKind
  url: string
}

export interface Candidate {
  url: string
  timeoutMs: number
}

export const addressSchema = z.object({ kind: z.enum(ADDRESS_KINDS), url: z.url().transform((url) => new URL(url).origin) })

/** What `GET /api/addresses` answers, without the kinds this build does not know. */
const addressesSchema = z.object({ addresses: z.array(z.unknown()) }).transform(({ addresses }) =>
  addresses.flatMap((address) => {
    const parsed = addressSchema.safeParse(address)
    return parsed.success ? [parsed.data] : []
  })
)

export function parseAddresses(body: unknown): Address[] {
  return addressesSchema.parse(body)
}

/** How the phone reaches a direct candidate: over the internet past the relay, or on the server's tailnet or LAN. */
const candidateViaSchema = z.union([directViaSchema, z.enum(["tailscale", "lan"])])
export type CandidateVia = z.infer<typeof candidateViaSchema>
/** The ways a punch may aim at, which the internet reaches. */
const PUNCHABLE: ReadonlySet<CandidateVia> = new Set(["ipv6", "public"])

/** A UDP address, such as `203.0.113.7:51234`, where the server takes QUIC past the relay. */
export interface DirectCandidate {
  address: string
  via: CandidateVia
}

/** Whether a punch may aim at `candidate`: never one on the server's tailnet or LAN. */
export function punchable(candidate: DirectCandidate): boolean {
  return PUNCHABLE.has(candidate.via)
}

/** Where the server takes QUIC past the relay, and the host name a connection there must carry. */
export interface DirectPaths {
  host: string
  candidates: DirectCandidate[]
}

const directCandidateSchema = z.object({ address: z.string().min(1), via: candidateViaSchema })

/** What `GET /api/addresses` says of direct paths, without the ways this build does not know. */
const directSchema = z.object({ direct: z.array(z.unknown()).default([]), direct_host: z.string().min(1).optional() })

/** The direct paths the server listed beside its addresses, or null from a server that lists none. */
export function parseDirect(body: unknown): DirectPaths | null {
  const parsed = directSchema.safeParse(body)
  if (!parsed.success || parsed.data.direct_host === undefined) return null
  const candidates = parsed.data.direct.flatMap((candidate) => {
    const known = directCandidateSchema.safeParse(candidate)
    return known.success ? [known.data] : []
  })
  return candidates.length === 0 ? null : { host: parsed.data.direct_host, candidates }
}

/** The kind of the address a sign-in link opened: `caudra connect` serves only HTTPS. */
export function pairedKind(origin: string): AddressKind {
  return new URL(origin).protocol === "https:" ? "connect" : "direct"
}

/** `addresses` direct first, then Tailscale, then connect, each kind in its own order. */
export function byKind(addresses: readonly Address[]): Address[] {
  return addresses.toSorted((a, b) => PROBE_ORDER[a.kind] - PROBE_ORDER[b.kind])
}

/** The addresses to try, in order: the one that last worked, then direct, Tailscale, and connect. */
export function probeOrder(addresses: readonly Address[], lastWorking: string | null): Candidate[] {
  const timeoutOf = (kind: AddressKind) => (kind === "connect" ? CONNECT_PROBE_MS : NEARBY_PROBE_MS)
  const candidates = byKind(addresses).map((address) => ({ url: address.url, timeoutMs: timeoutOf(address.kind) }))
  if (lastWorking === null) return candidates
  const last = candidates.find((candidate) => candidate.url === lastWorking) ?? { url: lastWorking, timeoutMs: NEARBY_PROBE_MS }
  return [last, ...candidates.filter((candidate) => candidate !== last)]
}

/**
 * The first answering address, or the most useful failure if none answers.
 * Every probe starts at once, so an address further down costs no extra wait
 * once those before it have failed.
 */
export async function firstReachable(
  candidates: readonly Candidate[],
  probe: (candidate: Candidate) => Promise<ConnectionFailure | null>
): Promise<{ url: string; failure: null } | { url: null; failure: ConnectionFailure }> {
  const outcomes = candidates.map((candidate) => probe(candidate).catch(transportFailure))
  let failure: ConnectionFailure = "unreachable"
  for (const [index, outcome] of outcomes.entries()) {
    const reason = await outcome
    // Probes send no token. A 401 identifies a candidate, not a revoked device.
    if (reason === null || reason === "signed-out") return { url: candidates[index]!.url, failure: null }
    failure = bestFailure(failure, reason)
  }
  return { url: null, failure }
}
