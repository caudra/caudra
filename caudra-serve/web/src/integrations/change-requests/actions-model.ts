import type { Capabilities, ChangeRequestDetail, MergeInput, Repo } from "@/integrations/schema"

export const METHOD_LABELS: Record<MergeInput["method"], string> = { merge: "Merge commit", squash: "Squash and merge", rebase: "Rebase and merge" }
const METHOD_KEY = "caudra.integration.merge-method:"
export type PrimaryAction = "merged" | "closed" | "conflicted" | "draft" | "auto_merge" | "enable_auto_merge" | "merge"

export function primaryAction(detail: ChangeRequestDetail, capabilities: Capabilities): PrimaryAction {
  if (detail.state === "merged") return "merged"
  if (detail.state === "closed") return "closed"
  if (detail.mergeable === "conflicted") return "conflicted"
  if (detail.draft) return "draft"
  if (detail.auto_merge) return "auto_merge"
  if (detail.merge_queue || (capabilities.auto_merge && detail.auto_merge_allowed && detail.checks !== "success")) return "enable_auto_merge"
  return "merge"
}

export function defaultMethod(methods: MergeInput["method"][], previous: string | null): MergeInput["method"] | undefined {
  return methods.find(method => method === previous) ?? methods[0]
}
export function methodStorageKey({ host, repo }: Repo): string { return METHOD_KEY + JSON.stringify([host, repo]) }
export function lastMethod(repo: Repo): string | null {
  try { return localStorage.getItem(methodStorageKey(repo)) } catch { return null }
}
export function rememberMethod(repo: Repo, method: MergeInput["method"]) {
  try { localStorage.setItem(methodStorageKey(repo), method) } catch {}
}
