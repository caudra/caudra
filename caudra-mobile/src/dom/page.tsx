import "~/dom/storage"
import "~/dom/web.css"

import { useLayoutEffect, type ReactNode } from "react"

const DARK = "dark"
const LIGHT = "light"

/**
 * The top element of a full-screen DOM component, in the app's theme. Import it before any web
 * module, so the storage shim is in place when they load. Expo's `#root` is a flex row, so the page
 * sets its own width.
 */
export function DomPage({ dark, children }: { dark: boolean; children: ReactNode }) {
  useLayoutEffect(() => {
    document.documentElement.classList.toggle(DARK, dark)
    document.documentElement.style.colorScheme = dark ? DARK : LIGHT
  }, [dark])
  return <div className="flex h-screen w-screen flex-col overflow-hidden bg-background text-foreground">{children}</div>
}
