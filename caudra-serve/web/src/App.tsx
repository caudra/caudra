import { useEffect } from "react"
import { Outlet } from "@tanstack/react-router"

import { ConnectionBanner } from "#web/components/connection-banner"
import { useAppliedEffects } from "#web/components/effects"
import { Shortcuts } from "#web/components/shortcuts"
import { useAppliedTheme } from "#web/components/theme"
import { Workspace } from "#web/components/workspace"
import { SidebarProvider, useSidebar } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { Toaster } from "#web/components/ui/sonner"
import { useKeyboardDismissal } from "#web/hooks/use-keyboard-dismissal"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useVisualViewport } from "#web/hooks/use-visual-viewport"
import { NewArtifactsProvider } from "#web/media/new-artifacts"
import { useFleetShown } from "#web/router"
import { SessionPickerHost } from "#web/sessions/send-to-session"

const PHONE_TOAST_OFFSET = { bottom: "calc(4.5rem + env(safe-area-inset-bottom))" }

/** The workspace, which stays mounted behind a fleet page so its tabs, editors and terminals come back as they were.
 * A signed-out page shows the workspace's sign-in instead of the fleet page. */
function Pages() {
  const fleet = useFleetShown()
  const { setOpenMobile } = useSidebar()
  useEffect(() => {
    if (fleet) setOpenMobile(false)
  }, [fleet, setOpenMobile])
  return (
    <>
      <div className={fleet ? "hidden" : "contents"} data-testid="workspace">
        <Workspace />
      </div>
      {fleet && <Outlet />}
    </>
  )
}

export function App() {
  useVisualViewport()
  useKeyboardDismissal()
  useAppliedTheme()
  useAppliedEffects()
  const phone = usePhoneLayout()
  return (
    <TooltipProvider>
      <SidebarProvider className="app-shell min-h-0 flex-col">
        <NewArtifactsProvider>
          <Shortcuts>
            <ConnectionBanner />
            <Pages />
            <SessionPickerHost />
          </Shortcuts>
        </NewArtifactsProvider>
      </SidebarProvider>
      <Toaster
        position="top-center"
        {...(phone && { offset: PHONE_TOAST_OFFSET, mobileOffset: PHONE_TOAST_OFFSET })}
      />
    </TooltipProvider>
  )
}
