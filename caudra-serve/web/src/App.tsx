import { Brand } from "@/components/brand"
import { ConnectionBanner } from "@/components/connection-banner"
import { useAppliedEffects } from "@/components/effects"
import { NewSessionButton, SearchEverythingButton, SidebarToggle } from "@/components/shell"
import { Shortcuts } from "@/components/shortcuts"
import { useAppliedTheme } from "@/components/theme"
import { Workspace } from "@/components/workspace"
import { SidebarProvider } from "@/components/ui/sidebar"
import { TooltipProvider } from "@/components/ui/tooltip"
import { Toaster } from "@/components/ui/sonner"
import { useKeyboardDismissal } from "@/hooks/use-keyboard-dismissal"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { useVisualViewport } from "@/hooks/use-visual-viewport"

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
          {phone && (
            <header className="app-header flex min-h-12 shrink-0 items-center gap-2 border-b px-3">
              <SidebarToggle />
              <Brand className="mr-auto" />
              <SearchEverythingButton />
              <NewSessionButton />
            </header>
          )}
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
