import type { RenameWarning } from "@/providers/api"
import { P } from "@/providers/text"

const MAX_SLUG_LENGTH = 128
const SLUG = /^[a-z0-9]+(-[a-z0-9]+)*$/
const RESERVED = ["version", "decisions", "embeddings", "images", "switching"]

export const RENAME_PROVIDER = "Rename provider"
export const NEW_SLUG = "New slug"
export const RENAMED_WARNINGS = "Renamed. Some things need a change by hand:"
export const SLUG_RULES = "Use lowercase letters and digits in words joined by single hyphens, up to 128 characters."
export const reservedText = (slug: string) => `${slug} is a key of providers.toml, so no provider can use it.`
export const renameDetail = (from: string) =>
  `Its accounts, usage history, settings and saved models move to the new slug. Model IDs change from ${from}/model to the new slug's, and the old IDs keep working.`
export const nodesFollow = (nodes: number) =>
  nodes === 1
    ? "1 node borrows this provider from this hub. It moves to the new slug too and keeps its running sessions."
    : `${nodes} nodes borrow this provider from this hub. They move to the new slug too and keep their running sessions.`

/** Why a node would refuse `slug` as a provider's new slug, as `rename_provider` does, null when it takes it. */
export function slugProblem(slug: string, taken: readonly string[]): string | null {
  if (RESERVED.includes(slug)) return reservedText(slug)
  if (!SLUG.test(slug) || slug.length > MAX_SLUG_LENGTH) return SLUG_RULES
  return taken.includes(slug) ? P.taken : null
}

/** What the user has to change by hand after a rename, null for a warning this page does not know. */
export function warningText(warning: RenameWarning): string | null {
  switch (warning.kind) {
    case "env_name": {
      const { from, to, set } = warning as Extract<RenameWarning, { kind: "env_name" }>
      return `The provider now reads ${to} instead of ${from}.${set ? ` Move the value of ${from} to ${to}.` : ""}`
    }
    case "key_env_written": {
      const { name } = warning as Extract<RenameWarning, { kind: "key_env_written" }>
      return `The provider kept reading its key from ${name}, which its definition now names.`
    }
    case "model_filter": {
      const { key, pattern } = warning as Extract<RenameWarning, { kind: "model_filter" }>
      return `${key} in caudra.toml still matches the old slug with ${pattern}. Edit it to match the new one.`
    }
    case "history_kept": {
      const { rows } = warning as Extract<RenameWarning, { kind: "history_kept" }>
      return `${rows} history ${rows === 1 ? "row stays" : "rows stay"} under the old slug, because the new slug already had the same rows.`
    }
    default: return null
  }
}
