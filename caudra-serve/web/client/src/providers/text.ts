export const PROVIDERS = "Providers"
export const P = {
  reviewToml: "The saved TOML changed. Save to replace it with this draft, or revert to see the saved version.",
  custom: "Custom", builtin: "Built-in", hub_defined: "From hub", hub: "the hub", add: "Add provider", customProviders: "Custom providers", edit: "Edit", options: "Edit options…", view: "View", remove: "Remove", delete: "Delete", cancel: "Cancel", close: "Close", save: "Save", revert: "Revert", reload: "Reload",
  form: "Form", toml: "Edit as TOML", provider: "Provider", purposes: "Purposes", defaults: "Model defaults", models: "Models", addModel: "Add model", modelId: "Model ID", modelValues: "Model settings", slug: "Slug", addPrefix: "Add", inherit: "Inherit", none: "Takes none", on: "On", off: "Off", min: "Minimum", max: "Maximum", effort: "Effort levels", toggle: "Toggle", budget_tokens: "Token budget",
  discard: "Discard changes?", discardDetail: "Your unsaved changes in this tab will be lost.", confirmDiscard: "Discard", deleteCredentials: "Also delete saved credentials", keyRemoved: "The key will be removed when you save.", keepKey: "Keep existing key", keyHint: "Leave blank to keep the current key.",
  stale: "Providers changed elsewhere. Reload and review your edits before saving.", unsupported: "This machine does not share its provider settings.", loading: "Loading providers…", empty: "No providers in this group.", taken: "That slug is already in use.", newDetail: "Choose a slug and connection details. You can edit model options next.",
}
const labels: Record<string, string> = { display_name: "Display name", protocol: "Protocol", base_url: "Base URL", api_key_env: "API key environment variable", api_key: "API key", id: P.modelId, supports_pdf: "Supports PDF" }
export const fieldLabel = (name: string) => labels[name] ?? name.charAt(0).toUpperCase() + name.slice(1).replaceAll("_", " ")
export const definedBy = (hub: string | null) => `Defined by ${hub ?? P.hub}`
export const keyStatus = (state: string) => `API key: ${state}`
export const removeItem = (value: string) => `Remove ${value}`
export const deleteTitle = (name: string) => `Delete ${name}?`
export const deleteDetail = (slug: string) => `Remove the definition of ${slug} from this machine.`
export const lentToNodes = (nodes: string[]) => `Lent to ${nodes.join(", ")}`
