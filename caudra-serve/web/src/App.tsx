import { lazy, Suspense, useEffect } from "react"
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
import { askingStart } from "@/chat/machine/selectors"
import { useApp } from "@/store"

const ProjectQuestion = lazy(() => import("#web/composer/project-question"))
const LimitQuestion = lazy(() => import("#web/spaces/refusal-card").then((module) => ({ default: module.LimitQuestion })))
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

/** Asks about the folder of a new chat that waits for the answer. A signed-out page asks once it is signed in again. */
export function ProjectQuestionHost() {
  const request = useApp((state) => (state.connection === "signed-out" ? undefined : askingStart(state)))
  return request === undefined ? null : <Suspense fallback={null}><ProjectQuestion key={request} request={request} /></Suspense>
}

/** Asks before a card in a chat allows or blocks something in a space. A signed-out page asks once it is signed in again. */
export function LimitQuestionHost() {
  const asked = useApp((state) => state.connection !== "signed-out" && state.limitQuestion !== null)
  return asked ? <Suspense fallback={null}><LimitQuestion /></Suspense> : null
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
            <ProjectQuestionHost />
            <LimitQuestionHost />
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
