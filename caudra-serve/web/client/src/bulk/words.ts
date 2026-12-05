export const APPLY_TO_OTHERS = "Apply to other nodes…"
export const APPLY_SETTING = "Apply settings…"
export const APPLY_STRATEGY = "Apply credential strategy…"
export const applyKeyLabel = (label: string) => `Apply ${label} to other nodes`
export const SHOW_NODES = "Show nodes"
export const HIDE_NODES = "Hide nodes"
export const chosenCount = (kind: "setting" | "strategy", count: number) =>
  kind === "setting" ? `${count} ${count === 1 ? "setting" : "settings"} selected` : `${count} ${count === 1 ? "field" : "fields"} selected`
