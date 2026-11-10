import { useEffect, useSyncExternalStore } from "react"

import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"

export const THEMES = { light: "Light", dark: "Dark", system: "System" } as const
export type Theme = keyof typeof THEMES
export const THEME_KEY = "caudra-theme"

const listeners = new Set<() => void>()
let chosen: Theme | null = null

function savedTheme(): Theme {
  try {
    const saved = localStorage.getItem(THEME_KEY)
    return saved === "dark" || saved === "light" ? saved : "system"
  } catch {
    return "system"
  }
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}

const theme = () => (chosen ??= savedTheme())

export function setTheme(next: Theme) {
  chosen = next
  try {
    localStorage.setItem(THEME_KEY, next)
  } catch {
    // The current page can still change theme.
  }
  for (const listener of listeners) listener()
}

export function useTheme(): Theme {
  return useSyncExternalStore(subscribe, theme, theme)
}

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

export function ThemePicker() {
  const theme = useTheme()
  return (
    <Select value={theme} onValueChange={setTheme}>
      <SelectTrigger aria-label="Theme" size="sm"><SelectValue /></SelectTrigger>
      <SelectContent>
        {Object.entries(THEMES).map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
      </SelectContent>
    </Select>
  )
}
