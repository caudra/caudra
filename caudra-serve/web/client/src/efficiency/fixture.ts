import type { EfficiencyReport, EfficiencyTask } from "@/efficiency/api"

export const efficiencyTask: EfficiencyTask = {
  id: 1, session_id: "ses_01jcz6vq8hf3t9xw2y5kbn4m7a", kind: "main", started_at_ms: 1_700_000_000_000, closed_at_ms: 1_700_000_060_000,
  close_reason: "new_request", outcome: "succeeded", outcome_source: "judge", confirmed: true, uncertain: false,
  turns: 2, corrections: 0, provider: "anthropic", model: "opus", effort: "high", mixed: false, task_type: "feature", size: 3,
  cwd: "/home/me/repo", project: "/home/me/repo", steps: 6, tool_calls: 8, tool_errors: 1,
  input: 1_000, cache_read: 20_000, cache_write: 2_000, output: 800, reasoning: 200, reasoning_estimated: false,
  cost: 0.4, unpriced: 0, subscription: false, subagent_cost: 0, compaction_cost: 0, duration_ms: 60_000,
  capabilities: { long_context: false, recall: null, multi_step: true, tool_use: false, writing: false, code_changes: true }, wrote_files: true,
}

export const efficiencyReport = (tasks: EfficiencyTask[] = [efficiencyTask], change: Partial<EfficiencyReport> = {}): EfficiencyReport => ({
  version: 1, from: null, to: 1_700_000_100, tasks, truncated: false, judge: { turns: 3, cost: 0.02, tokens: 4_000, unpriced: 0, awaiting: 1 }, ...change,
})
