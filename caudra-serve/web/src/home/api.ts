import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { instancePath } from "@/nodes/routing"
import type { Fetch, TokenStorage } from "@/store/shell"

const NOT_FOUND = 404

const commitSchema = z.object({
  project: z.string(),
  worktree: z.string(),
  branch: z.string().nullable(),
  id: z.string(),
  summary: z.string(),
  author: z.string(),
  /** Unix seconds. */
  time: z.number(),
  origin: z.object({ session: z.string(), title: z.string(), cwd: z.string() }).nullable(),
})

const cardSchema = z.object({
  project: z.string(),
  worktree: z.string(),
  repository: z.string(),
  card: z.string(),
  title: z.string(),
  lane: z.string(),
  lane_name: z.string(),
  /** Unix milliseconds. */
  updated: z.number(),
  sessions: z.array(z.string()),
})

const overviewSchema = z.object({ commits: z.array(commitSchema), cards: z.array(cardSchema) })

/** Where a node's overview item lives: its machine and instance. */
export interface Located {
  node: NodeId
  instance?: string
}

export type OverviewCommit = z.infer<typeof commitSchema> & Located
export type OverviewCard = z.infer<typeof cardSchema> & Located
export type Overview = { commits: OverviewCommit[]; cards: OverviewCard[] }

export const EMPTY_OVERVIEW: Overview = { commits: [], cards: [] }

/** What a node's overview covers: every checkout, or one project's or one worktree's. */
export type OverviewScope = { project: string } | { worktree: string } | null

/** A node's newest commits and open board cards, each named with the node.
 * A node too old to answer has none. */
export async function fetchOverview(fetch: Fetch, storage: TokenStorage, where: Located, scope: OverviewScope, limit: number): Promise<Overview> {
  const query = new URLSearchParams({ commits: String(limit), cards: String(limit), ...scope })
  try {
    const response = await signedIn(fetch, storage)(instancePath(`${nodePrefix(where.node)}/overview?${query}`, where.instance))
    const { commits, cards } = overviewSchema.parse(await response.json())
    const placed = where.node === SELF_NODE ? { node: SELF_NODE } : where
    return { commits: commits.map((commit) => ({ ...commit, ...placed })), cards: cards.map((card) => ({ ...card, ...placed })) }
  } catch (error) {
    if (error instanceof Refused && error.status === NOT_FOUND) return EMPTY_OVERVIEW
    throw error
  }
}

/** The overviews of several nodes as one, newest first, at most `limit` of each. */
export function mergeOverviews(overviews: Overview[], limit: number): Overview {
  return {
    commits: overviews.flatMap((overview) => overview.commits).sort((a, b) => b.time - a.time).slice(0, limit),
    cards: overviews.flatMap((overview) => overview.cards).sort((a, b) => b.updated - a.updated).slice(0, limit),
  }
}
