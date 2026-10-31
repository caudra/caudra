import { useEffect, useState } from "react"

import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"

export type Theme = "light" | "dark" | "system"
const THEME_KEY = "caudra-theme"

export function ThemePicker() {
  const [theme, setTheme] = useState<Theme>(() => {
    try {
      const saved = localStorage.getItem(THEME_KEY)
      return saved === "dark" || saved === "light" ? saved : "system"
    } catch {
      return "system"
    }
  })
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
  return (
    <Select value={theme} onValueChange={(value: Theme) => {
      setTheme(value)
      try { localStorage.setItem(THEME_KEY, value) } catch { /* The current page can still change theme. */ }
    }}>
      <SelectTrigger aria-label="Theme" size="sm"><SelectValue /></SelectTrigger>
      <SelectContent>
        <SelectItem value="light">Light</SelectItem>
        <SelectItem value="dark">Dark</SelectItem>
        <SelectItem value="system">System</SelectItem>
      </SelectContent>
    </Select>
  )
}
