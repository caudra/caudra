import { useEffect, useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { KeyboardIcon, PlusIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { useSidebar } from "@/components/ui/sidebar"
import { dispatchKey, keyContext, RESERVED_KEYS, SHELL_KEYS, shellContext, type Keybinding } from "@/lib/keybindings"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { newTerminalDirectory } from "@/lib/session-directory"

export function Shortcuts() {
  const [help, setHelp] = useState(false)
  const router = useRouter()
  const { panel, setPanel } = usePanel()
  const { toggleSidebar } = useSidebar()
  const online = useApp((state) => state.connection === "online")
  const directory = useApp(newTerminalDirectory)
  const newSession = useApp((state) => state.newSession)
  const start = () => {
    if (directory) {
      void newSession(directory)
    } else {
      void router.navigate({ to: "/", search: { panel: "chat" } }).then(() => {
        document.querySelector<HTMLInputElement>('[data-testid="cwd"]')?.focus()
      })
    }
  }
  const bindings: Keybinding[] = [
    { id: "new-session", keys: SHELL_KEYS.newSession, label: "New session", when: (context) => shellContext(context) && context.online, run: start },
    { id: "sidebar", keys: SHELL_KEYS.sidebar, label: "Toggle sidebar", when: shellContext, run: toggleSidebar },
    { id: "panel", keys: SHELL_KEYS.panel, label: "Toggle right panel", when: shellContext, run: () => setPanel(panel === "chat" ? "files" : "chat") },
    { id: "help", keys: SHELL_KEYS.help, label: "Keyboard shortcuts", when: shellContext, run: () => setHelp(true) },
    ...RESERVED_KEYS.map((binding) => ({ ...binding, when: shellContext })),
  ]
  useEffect(() => {
    const mac = /Mac|iPhone|iPad/.test(navigator.platform)
    const handle = (event: KeyboardEvent) => dispatchKey(event, bindings, keyContext(event.target, online), mac)
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [bindings, online])
  return <>
    <Button variant="ghost" size="icon-sm" aria-label="New session" disabled={!online} onClick={start}><PlusIcon /></Button>
    <Button variant="ghost" size="icon-sm" aria-label="Keyboard shortcuts" onClick={() => setHelp(true)}><KeyboardIcon /></Button>
    <Dialog open={help} onOpenChange={setHelp}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogDescription>Shortcuts leave text fields and terminals alone. Mod is Command on Mac, Ctrl elsewhere.</DialogDescription>
        </DialogHeader>
        <dl className="space-y-3 text-sm">
          {bindings.map((binding) => <div key={binding.id} className="flex items-center justify-between gap-4">
            <dt>{binding.label}{!binding.run && <span className="ml-2 text-xs text-muted-foreground">Reserved</span>}</dt>
            <dd><kbd className="rounded border bg-muted px-2 py-1 font-mono text-xs">{binding.keys}</kbd></dd>
          </div>)}
        </dl>
      </DialogContent>
    </Dialog>
  </>
}
