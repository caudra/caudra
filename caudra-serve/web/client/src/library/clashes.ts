import { eachAtMost, NODES_AT_ONCE } from "@/provider-accounts/fleet"
import { KIND_OF_HUB, type HubLibraryReply, type LibraryKind, type LibraryReply } from "@/library/api"
import { NAME_IN_BATCH, NAME_IN_TARGET, nameProblem, REPLACED_TWICE, REPLACE_OTHER_KIND, RUN_STOPPED, type RunOutcome } from "@/library/text"

const SLUG_GAPS = /[^a-z0-9_-]+/g
const EDGE_DASHES = /^-+|-+$/g

/** An entry a batch may clash with, as the place it saves to keeps it. A node's own entry has its name as its id. */
export interface Existing {
  id: string
  kind: LibraryKind
  name: string
  revision: string
  /** One of the hub's own files rather than a copy the library keeps. */
  own: boolean
}

/** One entry a batch saves: as `name` of `kind`, over `replace` instead, or not at all while `skip`. */
export interface Planned {
  key: string
  kind: LibraryKind
  name: string
  skip: boolean
  replace: Existing | null
}

/** What saving one entry of a batch did. */
export interface RunResult {
  key: string
  outcome: RunOutcome
  reason?: string
  /** The hub library entry it made or replaced. */
  id?: string
}

/** The entries the hub library lists, as a batch saving into it may clash with them. */
export const hubExisting = (reply: HubLibraryReply): Existing[] =>
  reply.entries.map((entry) => ({ id: entry.id, kind: KIND_OF_HUB[entry.kind], name: entry.name, revision: entry.revision, own: entry.source === "own" }))

/** A node's own entries, as a batch saving onto the node may clash with them. */
export const nodeExisting = (reply: LibraryReply): Existing[] =>
  (["skills", "profiles", "commands"] as const).flatMap((kind) => reply[kind].own.map((entry) => ({ id: entry.name, kind, name: entry.name, revision: entry.revision, own: false })))

/** Whether entries of two kinds may not share a name: never of one kind, and in the hub library never a skill and a
 * command either, as a session would offer the skill in place of the command. */
export const sharesName = (left: LibraryKind, right: LibraryKind, acrossKinds: boolean) =>
  left === right || (acrossKinds && left !== "profiles" && right !== "profiles")

/** The entry of `existing` that `name` of `kind` clashes with, one of the same kind first. */
export function clashOf(kind: LibraryKind, name: string, existing: readonly Existing[], acrossKinds: boolean): Existing | undefined {
  return existing.find((other) => other.name === name && other.kind === kind) ?? existing.find((other) => other.name === name && sharesName(other.kind, kind, acrossKinds))
}

/** The name an entry ends up with: the one it replaces, else its own. */
const finalName = (item: Planned) => item.replace?.name ?? item.name

/** Why each entry of `planned` cannot save as planned, by key, as the server would refuse it: a name it would not take,
 * a name `existing` or an earlier entry of the batch holds, or a replace of another kind or of an entry an earlier one
 * replaces. A skipped entry has none. */
export function planProblems(planned: readonly Planned[], existing: readonly Existing[], acrossKinds: boolean): Map<string, string> {
  const problems = new Map<string, string>()
  const taken: Planned[] = []
  const replaced = new Set<string>()
  for (const item of planned) {
    if (item.skip) continue
    const own = item.replace === null
      ? nameProblem(item.kind, item.name) ?? (clashOf(item.kind, item.name, existing, acrossKinds) === undefined ? null : NAME_IN_TARGET)
      : item.replace.kind !== item.kind ? REPLACE_OTHER_KIND : replaced.has(item.replace.id) ? REPLACED_TWICE : null
    const batch = taken.some((other) => finalName(other) === finalName(item) && sharesName(other.kind, item.kind, acrossKinds)) ? NAME_IN_BATCH : null
    const problem = own ?? batch
    if (problem !== null) {
      problems.set(item.key, problem)
      continue
    }
    if (item.replace !== null) replaced.add(item.replace.id)
    taken.push(item)
  }
  return problems
}

/** `name` with `label` after it, as a rename that sets one node's copy apart, such as `review-gpu`. */
export function suggestedName(name: string, label: string): string {
  const slug = label.toLowerCase().replace(SLUG_GAPS, "-").replace(EDGE_DASHES, "")
  return slug === "" ? name : `${name}-${slug}`
}

export interface RunOptions {
  /** Hears each entry's result as soon as it settles, before the rest. */
  settle: (result: RunResult) => void
  /** Starts no further entry. Saves already sent still settle, and every entry never started settles as skipped. */
  signal?: AbortSignal
}

/** Runs `work` for each of `items`, at most [`NODES_AT_ONCE`] at a time, each result heard as it settles. */
export async function runEach<T extends { key: string }>(items: readonly T[], work: (item: T) => Promise<RunResult>, { settle, signal }: RunOptions): Promise<void> {
  const started = new Set<string>()
  try {
    await eachAtMost(items, NODES_AT_ONCE, async (item) => {
      started.add(item.key)
      settle(await work(item))
    }, signal)
  } catch (error) {
    if (!signal?.aborted) throw error
    for (const item of items) if (!started.has(item.key)) settle({ key: item.key, outcome: "skipped", reason: RUN_STOPPED })
  }
}

/** How many results came out each way. */
export const outcomeCounts = (results: readonly RunResult[]): Partial<Record<RunOutcome, number>> =>
  results.reduce<Partial<Record<RunOutcome, number>>>((counts, result) => ({ ...counts, [result.outcome]: (counts[result.outcome] ?? 0) + 1 }), {})
