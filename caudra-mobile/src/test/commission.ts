import type { CommissionView } from "@/inbox/api"
import { SELF_NODE } from "@/lib/node"

export const WORKER = "worker-session"
export const RUNNING = {
  id: "com_01", requester: "req", assignee: "asg", state: "in_progress", approval: "none", deadline_ms: null,
  result: null, reason: null, progress: "Running tests", revision: 3, created_ms: 1, updated_ms: 2, text: "Fix the build",
  requester_alias: "lead", assignee_alias: "builder", notes: [],
  live: { session: WORKER, node: "hub", attempt: 1, claimed_ms: 2 }, watch: { node: SELF_NODE, machine: "studio" },
} satisfies CommissionView
