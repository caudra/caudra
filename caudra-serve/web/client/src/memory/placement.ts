import { refusalKind, refusedStale } from "@/headless/use-node-library"
import { Refused } from "@/lib/api"
import { UNATTENDED_POLICY, type MemoryClient, type MemoryOwner, type PlacementStatus } from "@/memory/api"

const BUSY = "placement_busy"

/** The checkout a review runs in without asking: the one the server names, or the only one. */
export const defaultCheckout = (status: Pick<PlacementStatus, "project" | "projects">) => status.project ?? (status.projects.length === 1 ? status.projects[0]!.id : null)

/** Several checkouts see the collection and the server names none of them. */
export const ambiguous = (status: Pick<PlacementStatus, "project" | "projects">) => defaultCheckout(status) === null && status.projects.length > 1

/** How a start ended: a review runs in `checkout`, the new one or one with the same rules started before (`busy`), the
 * operator has to pick a checkout first, or no checkout sees the collection. */
export type PlacementStart =
  | { kind: "running"; checkout: string; job: number | null; busy: boolean; status: PlacementStatus | null }
  | { kind: "choose"; status: PlacementStatus }
  | { kind: "none"; status: PlacementStatus }

type Client = Pick<MemoryClient, "placement" | "startPlacement" | "collection">

/** Starts an unattended placement review of collection `id` at `revision`, in `checkout` or else the default one. The
 * server replaces a review of other rules and answers a review of the same rules with that review. A collection
 * changed since `revision` is read again, `onStale` hears it, and the start is tried once more at the new revision. */
export async function startReview(client: Client, owner: MemoryOwner, id: string, revision: number, checkout: string | null, onStale?: () => void): Promise<PlacementStart> {
  let picked = checkout
  if (picked === null) {
    const status = await client.placement(owner, id, null)
    if (status.projects.length === 0) return { kind: "none", status }
    picked = defaultCheckout(status)
    if (picked === null) return { kind: "choose", status }
  }
  const request = { project: picked, policy: UNATTENDED_POLICY } as const
  try {
    let status: PlacementStatus
    try {
      status = await client.startPlacement(owner, id, revision, request)
    } catch (error) {
      if (!refusedStale(error)) throw error
      onStale?.()
      status = await client.startPlacement(owner, id, (await client.collection(owner, id)).revision, request)
    }
    return { kind: "running", checkout: picked, job: status.review?.id ?? null, busy: false, status }
  } catch (error) {
    const review = error instanceof Refused && refusalKind(error) === BUSY ? (error.details as { review?: { id?: unknown } } | undefined)?.review : undefined
    if (typeof review?.id !== "number") throw error
    return { kind: "running", checkout: picked, job: review.id, busy: true, status: null }
  }
}
