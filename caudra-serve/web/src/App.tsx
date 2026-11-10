import { ConnectionBanner } from "@/components/connection-banner"
import { KeyboardShortcutsButton, NewSessionButton, SearchEverythingButton } from "@/components/shell"
import { Shortcuts } from "@/components/shortcuts"
import { ThemePicker, useAppliedTheme } from "@/components/theme"
import { PanelToggle, Workspace } from "@/components/workspace"
import { SidebarProvider, SidebarTrigger } from "@/components/ui/sidebar"
import { TooltipProvider } from "@/components/ui/tooltip"
import { Toaster } from "@/components/ui/sonner"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { useVisualViewport } from "@/hooks/use-visual-viewport"

const PHONE_TOAST_OFFSET = { bottom: "calc(4.5rem + env(safe-area-inset-bottom))" }

export function App() {
  useVisualViewport()
  useAppliedTheme()
  const phone = usePhoneLayout()
  return (
    <TooltipProvider>
      <SidebarProvider className="app-shell min-h-0 flex-col">
        <Shortcuts>
          <header className="app-header flex min-h-12 shrink-0 items-center gap-2 border-b px-3">
            <SidebarTrigger />
            <h1 className="mr-auto text-sm font-medium">Caudra</h1>
            <SearchEverythingButton />
            <NewSessionButton />
            <KeyboardShortcutsButton className="max-md:hidden" />
            <ThemePicker />
            <PanelToggle />
          </header>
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
