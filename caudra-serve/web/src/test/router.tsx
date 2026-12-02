import { useState, type ReactNode } from "react"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"

/** `children` inside the app's router at `at` and its tooltips, as help buttons need. */
export function Routed({ children, at = "/" }: { children: ReactNode; at?: string }) {
  const [router] = useState(() => appRouter(createMemoryHistory({ initialEntries: [at] })))
  return (
    <RouterContextProvider router={router}>
      <TooltipProvider>{children}</TooltipProvider>
    </RouterContextProvider>
  )
}
