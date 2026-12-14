import { lendingReason } from "@/hub-provider-accounts/text"
import type { KeyState } from "@/providers/form"

export const PROVIDERS = "Providers"
export const P = {
  reviewToml: "The saved TOML changed. Save to replace it with this draft, or revert to see the saved version.",
  removeKey: "Remove key", noKey: "Send no key", newKey: "Enter a key for the new address", originKey: "The API key is for the old address. Enter a new key, or choose Remove key or Send no key.",
  keyFormats: "A key, {env:NAME}, or {file:PATH}",
  originCredentials: "Confirm before sending saved credentials, or the key from the key variable, to the new address.", keepCredentials: "Also send saved credentials and the key variable to the new address",
  custom: "Custom", builtin: "Built-in", hub_defined: "From hub", hub: "the hub", add: "Add provider", customProviders: "Custom providers", edit: "Edit", options: "Edit options…", view: "View", rename: "Rename", remove: "Remove", delete: "Delete", cancel: "Cancel", close: "Close", save: "Save", revert: "Revert", reload: "Reload",
  form: "Form", toml: "Edit as TOML", provider: "Provider", purposes: "Purposes", defaults: "Model defaults", models: "Models", addModel: "Add model", modelId: "Model ID", modelValues: "Model settings", slug: "Slug", addPrefix: "Add", inherit: "Inherit", none: "Takes none", on: "On", off: "Off", min: "Minimum", max: "Maximum", effort: "Effort levels", toggle: "Toggle", budget_tokens: "Token budget",
  discard: "Discard changes?", discardDetail: "Your unsaved changes in this tab will be lost.", confirmDiscard: "Discard", deleteProviderAccounts: "Also delete saved accounts", keepKey: "Keep existing key", keyHint: "Leave blank to keep the current key.",
  keyRemoved: "Saving removes the written key. Caudra then reads a saved login or the default key variable.",
  noKeySaved: "Saving writes api_key = \"\". Caudra then sends no key unless you log in.",
  stale: "Providers changed elsewhere. Reload and review your edits before saving.", unsupported: "This machine does not share its provider settings.", loading: "Loading providers…", empty: "No providers in this group.", taken: "That slug is already in use.", newDetail: "Choose a slug and connection details. You can edit model options next.",
}
const labels: Record<string, string> = { display_name: "Display name", protocol: "Protocol", base_url: "Base URL", api_key_env: "API key environment variable", api_key: "API key", id: P.modelId, supports_pdf: "Supports PDF" }
export const fieldLabel = (name: string) => labels[name] ?? name.charAt(0).toUpperCase() + name.slice(1).replaceAll("_", " ")
export const reasoningLabel = (scope: string) => `${scope}: ${fieldLabel("reasoning_options")}`
export function providerRefusal(kind: string, code?: string) {
  switch (kind) {
    case "key_for_old_origin": return `${P.originKey} ${P.originCredentials}`
    case "unlendable": return code ? `The hub cannot lend this provider because ${lendingReason(code)}.` : "The hub cannot lend this provider to a node."
    case "too_large": return "This definition is too large for the hub to send to a node."
    case "hidden_key": return "Only the API key can use the hidden placeholder. Replace it in the other field."
    case "builtin_provider": return "A built-in provider keeps its slug."
    case "hub_provider": return "The hub defines this provider, so only the hub can rename it."
    case "provider_exists": return "Another provider, or saved accounts or history, already use that slug. Choose another."
    case "lent_provider": return "The hub lends accounts for this provider, so it keeps its slug."
    case "partly_renamed": return "The rename did not finish. Rename again to finish it."
  }
}
export const definedBy = (hub: string | null) => `Defined by ${hub ?? P.hub}`
const KEY_STATUS: Record<Exclude<KeyState, "reference">, string> = {
  set: "providers.toml holds a key, hidden here.",
  unset: "providers.toml holds no key, so Caudra reads a saved login or the default key variable.",
  none: "Caudra sends no key unless you log in.",
}
/** What a provider's written `api_key` does, `text` being the reference as written. */
export const keyStatus = (state: KeyState, text?: string | null) =>
  state === "reference" ? `Caudra reads the key from ${text ?? "a reference"} when it needs it.` : KEY_STATUS[state]
export const removeItem = (value: string) => `Remove ${value}`
export const deleteTitle = (name: string) => `Delete ${name}?`
export const deleteDetail = (slug: string) => `Remove the definition of ${slug} from this machine.`
