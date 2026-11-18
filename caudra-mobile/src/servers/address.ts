import { z } from "zod"

export const ADDRESSES_PATH = "/api/addresses"
/** How long a direct or Tailscale address, or the one that last worked, has to answer. */
export const NEARBY_PROBE_MS = 3000
/** How long the `caudra connect` address has to answer through its relay. */
export const CONNECT_PROBE_MS = 10_000

const ADDRESS_KINDS = ["direct", "tailscale", "connect"] as const
const PROBE_ORDER: Record<AddressKind, number> = { direct: 0, tailscale: 1, connect: 2 }

export type AddressKind = (typeof ADDRESS_KINDS)[number]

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

/** The kind of the address a sign-in link opened: `caudra connect` serves only HTTPS. */
export function pairedKind(origin: string): AddressKind {
  return new URL(origin).protocol === "https:" ? "connect" : "direct"
}

/** The addresses to try, in order: the one that last worked, then direct, Tailscale, and connect. */
export function probeOrder(addresses: readonly Address[], lastWorking: string | null): Candidate[] {
  const timeoutOf = (kind: AddressKind) => (kind === "connect" ? CONNECT_PROBE_MS : NEARBY_PROBE_MS)
  const candidates = addresses
    .toSorted((a, b) => PROBE_ORDER[a.kind] - PROBE_ORDER[b.kind])
    .map((address) => ({ url: address.url, timeoutMs: timeoutOf(address.kind) }))
  if (lastWorking === null) return candidates
  const last = candidates.find((candidate) => candidate.url === lastWorking) ?? { url: lastWorking, timeoutMs: NEARBY_PROBE_MS }
  return [last, ...candidates.filter((candidate) => candidate !== last)]
}

/**
 * The first of `candidates` that answers `probe` within its time, or null.
 * Every probe starts at once, so an address further down costs no extra wait
 * once those before it have failed.
 */
export async function firstReachable(
  candidates: readonly Candidate[],
  probe: (candidate: Candidate) => Promise<boolean>
): Promise<string | null> {
  const outcomes = candidates.map((candidate) => probe(candidate).catch(() => false))
  for (const [index, outcome] of outcomes.entries()) {
    if (await outcome) return candidates[index]!.url
  }
  return null
}
