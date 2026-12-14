import type { RenameWarning } from "@/providers/api"
import { RESERVED_SLUGS } from "@/providers/reserved-slugs"
import { P } from "@/providers/text"

const MAX_SLUG_LENGTH = 128
/** caudra-link's `MAX_HUB_PROVIDER_SLUG_CHARS`: the longest slug a node takes for a provider a hub lends it. */
const MAX_LENT_SLUG_LENGTH = 64
const SLUG = /^[a-z0-9]+(-[a-z0-9]+)*$/

export const RENAME_PROVIDER = "Rename provider"
export const NEW_SLUG = "New slug"
export const RENAMED_WARNINGS = "Renamed. Some things need a change by hand:"
export const SLUG_RULES = "Use lowercase letters and digits in words joined by single hyphens, up to 128 characters."
export const LENT_SLUG_RULES = "Nodes borrow this provider, and they take a slug of up to 64 characters."
export const reservedText = (slug: string) => `${slug} is a key of providers.toml, so no provider can use it.`
export const renameDetail = (from: string) =>
  `Its accounts, usage history, settings and saved models move to the new slug. Model IDs change from ${from}/model to the new slug's, and the old IDs keep working.`
export const nodesFollow = (nodes: number) =>
  nodes === 1
    ? "1 node borrows this provider from this hub. It moves to the new slug too and keeps its running sessions."
    : `${nodes} nodes borrow this provider from this hub. They move to the new slug too and keep their running sessions.`

/** Why a node would refuse `slug` as a provider's new slug, as `rename_provider` does, null when it takes it. A
 * provider the hub `lent` to nodes also keeps a slug they take. */
export function slugProblem(slug: string, taken: readonly string[], lent = false): string | null {
  if (RESERVED_SLUGS.includes(slug)) return reservedText(slug)
  if (!SLUG.test(slug) || slug.length > MAX_SLUG_LENGTH) return SLUG_RULES
  if (lent && slug.length > MAX_LENT_SLUG_LENGTH) return LENT_SLUG_RULES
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
      return `The provider keeps reading its key from ${name}, because its api_key now reads {env:${name}}.`
    }
    case "model_filter": {
      const { key, pattern } = warning as Extract<RenameWarning, { kind: "model_filter" }>
      return `${key} in caudra.toml still matches the old slug with ${pattern}. Edit it to match the new one.`
    }
    case "steering_kept": {
      const { key } = warning as Extract<RenameWarning, { kind: "steering_kept" }>
      return `Steering in caudra.toml keeps its settings for ${key}, because the new slug already had settings for that model. Merge them by hand.`
    }
    case "history_kept": {
      const { rows } = warning as Extract<RenameWarning, { kind: "history_kept" }>
      return `${rows} history ${rows === 1 ? "row stays" : "rows stay"} under the old slug, because the new slug already had the same rows.`
    }
    default: return null
  }
}
