import { useUniwind } from "uniwind"

const DARK_THEME = "dark"

/** Whether the app shows its dark theme, which DOM components follow through a prop. */
export function useDark(): boolean {
  return useUniwind().theme === DARK_THEME
}
