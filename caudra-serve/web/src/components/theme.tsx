import { useEffect } from "react"

import { choiceSetting } from "#web/lib/choice-setting"
import { mediaQueryHook } from "#web/hooks/use-mobile"

export const THEMES = [
  ["light", "Light"],
  ["dark", "Dark"],
  ["system", "System"],
] as const
export type Theme = (typeof THEMES)[number][0]
export const THEME_KEY = "caudra-theme"
const useSystemDark = mediaQueryHook("(prefers-color-scheme: dark)")

const theme = choiceSetting<Theme>(
  THEME_KEY,
  THEMES.map(([value]) => value),
  "system"
)

export const setTheme = theme.set
export const useTheme = theme.use

export function useResolvedTheme() {
  const theme = useTheme()
  const systemDark = useSystemDark()
  return theme === "system" ? (systemDark ? "dark" : "light") : theme
}

export function useAppliedTheme() {
  const theme = useResolvedTheme()
  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark")
    document.documentElement.style.colorScheme = theme
  }, [theme])
}
