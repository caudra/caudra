import { ZodError } from "zod"

import { managementRefusal, type ProviderAccountsSource } from "@/provider-accounts/fleet"
import { OFFLINE, useNodeReads } from "@/headless/use-node-reads"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { SpeedEndpoint } from "@/speed/api"
import type { AppState } from "@/store"

const UNSUPPORTED = "Speed estimates are not supported on this node."

export interface NodeSpeed {
  node: NodeId
  label: string
  problem: string | null
  endpoints: SpeedEndpoint[]
  canReset: boolean
}

async function readNode(state: AppState, { node, label, skipped }: ProviderAccountsSource, _: null, signal: AbortSignal): Promise<NodeSpeed> {
  const unavailable = (problem: string) => ({ node, label, problem, endpoints: [], canReset: false })
  if (skipped) return unavailable(skipped)
  try {
    const ops = await state.settingsClient.operations(node, signal)
    if (!ops.includes("speed.read")) return unavailable(UNSUPPORTED)
    const { endpoints } = await state.speedClient.report(node, signal)
    return { node, label, endpoints, canReset: ops.includes("speed.reset"), problem: null }
  } catch (cause) {
    const refused = managementRefusal(cause, OFFLINE)
    if (refused) return unavailable(refused.text)
    if (cause instanceof Refused && cause.status === 404) return unavailable(UNSUPPORTED)
    if (cause instanceof SyntaxError || cause instanceof ZodError) return unavailable("The node returned unreadable speed data.")
    return unavailable(`Could not load speed estimates: ${errorMessage(cause)}`)
  }
}

export function useSpeed(only: NodeId | undefined, active: boolean) {
  return useNodeReads(only, active, readNode, null)
}
