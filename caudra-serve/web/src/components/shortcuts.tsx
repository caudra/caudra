import { lazy, Suspense, useEffect, useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { KeyboardIcon, PlusIcon, SearchIcon } from "lucide-react"

import { cite } from "@/chat/cite"
import { CITE_KEYS, selectedContext } from "@/chat/cite-source"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { useSidebar } from "@/components/ui/sidebar"
import { requestDocsSearch } from "@/docs/links"
import { useDocsNavigation } from "@/docs/navigation"
import { useFocusReturn } from "@/hooks/use-focus-return"
import {
  dispatchKey,
  keyContext,
  RESERVED_KEYS,
  SHELL_KEYS,
  shellContext,
  type Keybinding,
} from "@/lib/keybindings"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { undoHistory } from "@/lib/undo"
import { undoFailed } from "@/lib/toast"
import { recordVisit } from "@/palette/ranking"
import type { PickerKind } from "@/workbench/picker"

const WorkbenchPicker = lazy(() => import("@/workbench/picker"))
const Palette = lazy(() => import("@/palette/palette"))
const NewSession = lazy(() => import("@/sessions/new-session"))

export function Shortcuts() {
  const router = useRouter()
  const [help, setHelp] = useState(false)
  const [picker, setPicker] = useState<PickerKind | null>(null)
  const [palette, setPalette] = useState(false)
  const [creating, setCreating] = useState(false)
  const [starting, setStarting] = useState(false)
  const returnFromHelp = useFocusReturn(help)
  const returnFromCreating = useFocusReturn(creating)
  const { panel, setPanel } = usePanel()
  const docs = useDocsNavigation()
  const { toggleSidebar } = useSidebar()
  const online = useApp((state) => state.connection === "online")
  const active = useApp((state) => state.activeSessionId)
  const listed = useApp((state) => state.listed)
  const open = useApp((state) => state.open)
  const seeSession = useApp((state) => state.seeSession)
  const addContext = useApp((state) => state.addContext)
  const start = () => setCreating(true)
  const next = (direction: -1 | 1) => {
    const rows = (listed ?? []).filter((row) => row.archivedAt == null)
    if (!rows.length) return
    const index = rows.findIndex((row) => row.id === active)
    open(rows[(index + direction + rows.length) % rows.length]!)
  }
  useEffect(() => {
    if (active) {
      seeSession(active)
      recordVisit(localStorage, active)
    }
  }, [active, seeSession])
  const bindings: Keybinding[] = [
    {
      id: "new-session",
      keys: SHELL_KEYS.newSession,
      label: "New session",
      when: (context) => shellContext(context) && context.online,
      run: start,
    },
    {
      id: "sidebar",
      keys: SHELL_KEYS.sidebar,
      label: "Toggle sidebar",
      when: shellContext,
      run: toggleSidebar,
    },
    {
      id: "panel",
      keys: SHELL_KEYS.panel,
      label: "Toggle right panel",
      when: shellContext,
      run: () => setPanel(panel === "chat" ? "files" : "chat"),
    },
    {
      id: "help",
      keys: SHELL_KEYS.help,
      label: "Keyboard shortcuts",
      when: shellContext,
      run: () => setHelp(true),
    },
    {
      id: "palette",
      keys: SHELL_KEYS.palette,
      label: "Command palette",
      when: (context) => context.online && !context.terminal && !context.dialog,
      run: () => setPalette(true),
    },
    {
      id: "docs",
      keys: SHELL_KEYS.docs,
      label: "Search the docs",
      when: (context) => context.online && !context.terminal && !context.dialog,
      run: () => {
        requestDocsSearch()
        docs.open()
      },
    },
    {
      id: "next-session",
      keys: SHELL_KEYS.nextSession,
      label: "Next session",
      when: (context) => shellContext(context) && context.online,
      run: () => next(1),
    },
    {
      id: "previous-session",
      keys: SHELL_KEYS.previousSession,
      label: "Previous session",
      when: (context) => shellContext(context) && context.online,
      run: () => next(-1),
    },
    {
      id: "undo",
      keys: SHELL_KEYS.undo,
      label: "Undo last change",
      when: shellContext,
      run: () => {
        void undoHistory.undo().catch(undoFailed)
      },
    },
    {
      id: "quick-open",
      keys: "mod+p",
      label: "Quick open",
      when: (context) => context.online && !context.terminal && !context.dialog,
      run: () => setPicker("quick"),
    },
    {
      id: "project-search",
      keys: "mod+shift+f",
      label: "Search project",
      when: (context) => context.online && !context.terminal && !context.dialog,
      run: () => setPicker("search"),
    },
    {
      id: "cite",
      keys: CITE_KEYS,
      label: "Cite selection in composer",
      when: (context) => !context.terminal && !context.dialog && active !== null && selectedContext() !== null,
      run: () => {
        if (active) cite(addContext, active)
      },
    },
    ...RESERVED_KEYS.filter((binding) => binding.id !== "quick-open").map((binding) => ({
      ...binding,
      when: shellContext,
    })),
  ]
  useEffect(() => {
    const mac = /Mac|iPhone|iPad/.test(navigator.platform)
    const handle = (event: KeyboardEvent) =>
      dispatchKey(event, bindings, keyContext(event.target, online), mac)
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [bindings, online])
  return (
    <>
      {picker && (
        <Suspense fallback={null}>
          <WorkbenchPicker kind={picker} close={() => setPicker(null)} />
        </Suspense>
      )}
      {palette && (
        <Suspense fallback={null}>
          <Palette
            close={() => setPalette(false)}
            actions={bindings
              .filter((binding) => binding.run && binding.id !== "palette")
              .map((binding) => ({ id: binding.id, label: binding.label, run: binding.run! }))}
          />
        </Suspense>
      )}
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Search everything"
        disabled={!online}
        onClick={() => setPalette(true)}
      >
        <SearchIcon />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="New session"
        disabled={!online}
        onClick={start}
      >
        <PlusIcon />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Keyboard shortcuts"
        className="max-md:hidden"
        onClick={() => setHelp(true)}
      >
        <KeyboardIcon />
      </Button>
      <Dialog open={help} onOpenChange={setHelp}>
        <DialogContent
          className="max-h-[90dvh] overflow-auto sm:max-w-lg"
          onCloseAutoFocus={returnFromHelp}
        >
          <DialogHeader>
            <DialogTitle>Keyboard shortcuts</DialogTitle>
            <DialogDescription>
              Search shortcuts also work while typing. Text fields, editors and terminals keep their
              own Undo. Mod is Command on Mac, Ctrl elsewhere.
            </DialogDescription>
          </DialogHeader>
          <dl className="space-y-3 text-sm">
            {bindings.map((binding) => (
              <div key={binding.id} className="flex items-center justify-between gap-4">
                <dt>
                  {binding.label}
                  {!binding.run && (
                    <span className="ml-2 text-xs text-muted-foreground">Reserved</span>
                  )}
                </dt>
                <dd>
                  <kbd className="rounded border bg-muted px-2 py-1 font-mono text-xs">
                    {binding.keys}
                  </kbd>
                </dd>
              </div>
            ))}
            <div className="flex items-center justify-between gap-4">
              <dt>Reorder focused pin</dt>
              <dd>
                <kbd className="rounded border bg-muted px-2 py-1 font-mono text-xs">
                  alt+shift+↑ / ↓
                </kbd>
              </dd>
            </div>
          </dl>
        </DialogContent>
      </Dialog>
      <Dialog
        open={creating}
        onOpenChange={(value) => {
          if (!starting) setCreating(value)
        }}
      >
        <DialogContent
          showCloseButton={!starting}
          onCloseAutoFocus={returnFromCreating}
          className="max-h-[90dvh] overflow-auto sm:max-w-lg"
        >
          <DialogHeader>
            <DialogTitle>New session</DialogTitle>
            <DialogDescription>Choose a project, worktree and model.</DialogDescription>
          </DialogHeader>
          {creating && (
            <Suspense fallback={<p role="status">Loading session options…</p>}>
              <NewSession
                onBusyChange={setStarting}
                complete={(id) => {
                  setCreating(false)
                  void router.navigate({
                    to: "/sessions/$sessionId",
                    params: { sessionId: id },
                    search: { panel: "chat" },
                  })
                }}
              />
            </Suspense>
          )}
        </DialogContent>
      </Dialog>
    </>
  )
}
