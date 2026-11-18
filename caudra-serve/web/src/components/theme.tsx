import { useEffect } from "react"

import { choiceSetting } from "#web/lib/choice-setting"

export const THEMES = [
  ["light", "Light"],
  ["dark", "Dark"],
  ["system", "System"],
] as const
export type Theme = (typeof THEMES)[number][0]
export const THEME_KEY = "caudra-theme"

const theme = choiceSetting<Theme>(
  THEME_KEY,
  THEMES.map(([value]) => value),
  "system"
)

export const setTheme = theme.set
export const useTheme = theme.use

/** Shows the page in the chosen theme, following the system's while that is the choice. */
export function useAppliedTheme() {
  const theme = useTheme()
  useEffect(() => {
    const system = matchMedia("(prefers-color-scheme: dark)")
    const apply = () => {
      const dark = theme === "dark" || (theme === "system" && system.matches)
      document.documentElement.classList.toggle("dark", dark)
      document.documentElement.style.colorScheme = dark ? "dark" : "light"
    }
    apply()
    system.addEventListener("change", apply)
    return () => system.removeEventListener("change", apply)
  }, [theme])
}
