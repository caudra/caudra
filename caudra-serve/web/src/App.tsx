import { ConnectionBanner } from "#web/components/connection-banner"
import { useAppliedEffects } from "#web/components/effects"
import { Shortcuts } from "#web/components/shortcuts"
import { useAppliedTheme } from "#web/components/theme"
import { Workspace } from "#web/components/workspace"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { Toaster } from "#web/components/ui/sonner"
import { useKeyboardDismissal } from "#web/hooks/use-keyboard-dismissal"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useVisualViewport } from "#web/hooks/use-visual-viewport"

const PHONE_TOAST_OFFSET = { bottom: "calc(4.5rem + env(safe-area-inset-bottom))" }

export function App() {
  useVisualViewport()
  useKeyboardDismissal()
  useAppliedTheme()
  useAppliedEffects()
  const phone = usePhoneLayout()
  return (
    <TooltipProvider>
      <SidebarProvider className="app-shell min-h-0 flex-col">
        <Shortcuts>
          <ConnectionBanner />
          <Workspace />
        </Shortcuts>
      </SidebarProvider>
      <Toaster
        position="top-center"
        {...(phone && { offset: PHONE_TOAST_OFFSET, mobileOffset: PHONE_TOAST_OFFSET })}
      />
    </TooltipProvider>
  )
}
