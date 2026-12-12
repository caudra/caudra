import { ZodError } from "zod"

import { managementRefusal, type ProviderAccountsSource } from "@/provider-accounts/fleet"
import type { EfficiencyTask, JudgeSpend, TaskKind } from "@/efficiency/api"
import { OFFLINE, useNodeReads } from "@/headless/use-node-reads"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import { MS_PER_SECOND } from "@/usage/calendar"
import { browserZone, rangeStart, type Range } from "@/usage/query"

export const EFFICIENCY_UNSUPPORTED = "Task efficiency is not supported on this node."
const READ_OPERATION = "efficiency.read"
const NOT_FOUND = 404

export interface EfficiencySearch {
  range: Range
  kind: TaskKind
  project?: string
}

export interface NodeEfficiency {
  node: NodeId
  label: string
  problem: string | null
  unsupported: boolean
  tasks: EfficiencyTask[]
  truncated: boolean
  judge: JudgeSpend | null
}

/** A task with the node that recorded it, as the fleet's tasks are read together. */
export type FleetTask = EfficiencyTask & { node: NodeId; nodeLabel: string }

export const fleetTasks = (nodes: readonly NodeEfficiency[]): FleetTask[] =>
  nodes.flatMap(({ node, label, tasks }) => tasks.map((task) => ({ ...task, node, nodeLabel: label })))

async function readNode(state: AppState, { node, label, skipped }: ProviderAccountsSource, { range, kind, project }: EfficiencySearch, signal: AbortSignal): Promise<NodeEfficiency> {
  const unavailable = (problem: string, unsupported = false) => ({ node, label, problem, unsupported, tasks: [], truncated: false, judge: null })
  if (skipped) return unavailable(skipped)
  try {
    if (!(await state.settingsClient.operations(node, signal)).includes(READ_OPERATION)) return unavailable(EFFICIENCY_UNSUPPORTED, true)
    const to = Math.ceil(Date.now() / MS_PER_SECOND)
    const { tasks, truncated, judge } = await state.efficiencyClient.report(node, { from: rangeStart(range, to, browserZone()), to, kind, project }, signal)
    return { node, label, problem: null, unsupported: false, tasks, truncated, judge }
  } catch (cause) {
    const refused = managementRefusal(cause, OFFLINE)
    if (refused) return unavailable(refused.text)
    if (cause instanceof Refused && cause.status === NOT_FOUND) return unavailable(EFFICIENCY_UNSUPPORTED, true)
    if (cause instanceof SyntaxError || cause instanceof ZodError) return unavailable("The node returned unreadable task data.")
    return unavailable(`Could not load task efficiency: ${errorMessage(cause)}`)
  }
}

/** Each node's tasks closed in `search.range`, of one kind and optionally one project, read again each minute. */
export function useEfficiency(only: NodeId | undefined, active: boolean, search: EfficiencySearch) {
  return useNodeReads(only, active, readNode, search)
}
