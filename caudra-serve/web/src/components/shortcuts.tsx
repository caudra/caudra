import { lazy, Suspense, useEffect, useMemo, useState, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"
import { useShallow } from "zustand/react/shallow"

import { shownSessions } from "@/center/model"
import { useChatActions, useTabBindings } from "@/center/tab-menu"
import { cite } from "@/chat/cite"
import { CITE_KEYS, selectedContext } from "@/chat/cite-source"
import { useDocumentTitle } from "@/components/document-title"
import { settingsActions } from "@/components/settings-menu"
import { ShellContext, type Shell } from "@/components/shell"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { useSidebar } from "@/components/ui/sidebar"
import { DevicesPanel } from "@/devices/devices-panel"
import { requestDocsSearch } from "@/docs/links"
import { useDocsNavigation } from "@/docs/navigation"
import { useFocusReturn } from "@/hooks/use-focus-return"
import {
  dispatchKey,
  EDITOR_KEYS,
  editorContext,
  keyContext,
  RESERVED_KEYS,
  SHELL_KEYS,
  shellContext,
  type Keybinding,
} from "@/lib/keybindings"
import { NodesPanel } from "@/nodes/nodes-panel"
import { usePanel } from "@/router"
import type { ListedSession } from "@/sessions/api"
import { useApp } from "@/store"
import { undoHistory } from "@/lib/undo"
import { undoFailed } from "@/lib/toast"
import { recordVisit } from "@/palette/ranking"
import { shownOrder, stepped } from "@/sessions/organization"
import { ARCHIVE_KEY, RENAME_KEY } from "@/sessions/session-row"
import { useOrganized } from "@/sessions/use-organized"
import type { PickerKind } from "@/workbench/picker"
import { useIntegrations } from "@/integrations/use-integrations"
import { issueConnections } from "@/integrations/issues/model"
import { useOpenPullRequests } from "@/integrations/change-requests/open"
import { searchNoun } from "@/integrations/change-requests/search-model"
import { sameHost } from "@/integrations/connection"
import { useWorktree } from "@/workbench/use-worktree"
import { useWordWrap } from "@/workbench/word-wrap-setting"
import { useLeaveGuard } from "@/components/leave-guard"
import { DELETE_WORD_KEY, deleteWordOnCtrlW } from "@/lib/word-delete"

const WorkbenchPicker = lazy(() => import("@/workbench/picker"))
const Palette = lazy(() => import("@/palette/palette"))
const IntegrationsDialog = lazy(() => import("@/integrations/settings-dialog"))
const IssuesDialog = lazy(() => import("@/integrations/issues/dialog"))
const NewSession = lazy(() => import("@/sessions/new-session"))
/** What the keyboard does in a text field or on a focused sidebar row, beside the shell's keys. */
const FIELD_KEYS = [
  ["Delete the word before the cursor", DELETE_WORD_KEY],
  ["Move between sessions", "↑ / ↓ / home / end"],
  ["Rename focused session", RENAME_KEY.toLowerCase()],
  ["Archive focused session", ARCHIVE_KEY],
  ["Select sessions to archive together", "shift or mod click"],
  ["Reorder focused pin", "alt+shift+↑ / ↓"],
]

/** Owns the page's keys and the dialogs they open, and lets `children` open the same ones. */
export function Shortcuts({ children }: { children: ReactNode }) {
  const router = useRouter()
  const [help, setHelp] = useState(false)
  const [picker, setPicker] = useState<PickerKind | null>(null)
  const [palette, setPalette] = useState(false)
  const [creating, setCreating] = useState(false)
  const [starting, setStarting] = useState(false)
  const [sheet, setSheet] = useState<"devices" | "nodes" | "integrations" | "issues" | null>(null)
  const worktree = useWorktree()
  const openPullRequests = useOpenPullRequests()
  const { data: integrations } = useIntegrations()
  const requestsNoun = searchNoun((integrations?.connections ?? []).filter(connection => !worktree?.remote || sameHost(connection.host, worktree.remote.host)).flatMap(connection => {
    const descriptor = integrations?.integrations.find(descriptor => descriptor.id === connection.integration)
    return descriptor?.capabilities.change_requests ? [{ descriptor }] : []
  }))
  const returnFromHelp = useFocusReturn(help)
  const returnFromCreating = useFocusReturn(creating)
  const returnFromSheet = useFocusReturn(sheet !== null)
  const shell = useMemo<Shell>(
    () => ({
      openPalette: () => setPalette(true),
      newSession: () => setCreating(true),
      openHelp: () => setHelp(true),
      openDevices: () => setSheet("devices"),
      openNodes: () => setSheet("nodes"),
      openIntegrations: () => setSheet("integrations"),
      openIssues: () => setSheet("issues"),
    }),
    []
  )
  const { panel, setPanel } = usePanel()
  const docs = useDocsNavigation()
  const { toggleSidebar } = useSidebar()
  const online = useApp((state) => state.connection === "online")
  const active = useApp((state) => state.activeSessionId)
  const open = useApp((state) => state.open)
  const seeSession = useApp((state) => state.seeSession)
  const addContext = useApp((state) => state.addContext)
  const organized = useOrganized()
  const tabBindings = useTabBindings()
  const chatActions = useChatActions(online)
  const [wordWrap, setWordWrap] = useWordWrap()
  useDocumentTitle(organized.needs.length)
  useLeaveGuard()
  useEffect(() => {
    window.addEventListener("keydown", deleteWordOnCtrlW)
    return () => window.removeEventListener("keydown", deleteWordOnCtrlW)
  }, [])
  const step = (rows: ListedSession[], direction: -1 | 1) => {
    const row = stepped(rows, active, direction)
    if (row !== null) open(row)
  }
  const next = (direction: -1 | 1) => step(shownOrder(organized), direction)
  const shown = useApp(useShallow((state) => shownSessions(state.center)))
  useEffect(() => {
    for (const id of shown) seeSession(id)
  }, [shown, seeSession])
  useEffect(() => {
    if (active) recordVisit(localStorage, active)
  }, [active])
  const bindings: Keybinding[] = [
    {
      id: "new-session",
      keys: SHELL_KEYS.newSession,
      label: "New session",
      when: (context) => shellContext(context) && context.online,
      run: shell.newSession,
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
      run: shell.openHelp,
    },
    {
      id: "palette",
      keys: SHELL_KEYS.palette,
      label: "Command palette",
      when: (context) => context.online && !context.terminal && !context.dialog,
      run: shell.openPalette,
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
      id: "next-needing",
      keys: SHELL_KEYS.nextNeeding,
      label: "Next session that needs you",
      when: (context) => shellContext(context) && context.online,
      run: () => step(organized.needs, 1),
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
      id: "word-wrap",
      keys: EDITOR_KEYS.wordWrap,
      label: "Toggle word wrap",
      when: editorContext,
      run: () => setWordWrap(!wordWrap),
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
    ...tabBindings,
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
  useEffect(() => {
    if (!online) setSheet(null)
  }, [online])
  return (
    <ShellContext.Provider value={shell}>
      {children}
      {picker && (
        <Suspense fallback={null}>
          <WorkbenchPicker kind={picker} close={() => setPicker(null)} />
        </Suspense>
      )}
      {palette && (
        <Suspense fallback={null}>
          <Palette
            close={() => setPalette(false)}
            actions={[
              ...bindings
                .filter((binding) => binding.run && binding.id !== "palette")
                .map((binding) => ({ id: binding.id, label: binding.label, run: binding.run! })),
              ...chatActions,
              ...settingsActions(shell, online),
              ...(online ? [{ id: "pull-requests", label: `${requestsNoun.charAt(0).toUpperCase()}${requestsNoun.slice(1)}s`, run: () => openPullRequests(worktree?.remote ? { host: worktree.remote.host, repo: worktree.remote.path } : undefined) }] : []),
              ...(online && integrations && issueConnections(integrations).length > 0 ? [{ id: "issues", label: "Find an issue", run: shell.openIssues }] : []),
            ]}
          />
        </Suspense>
      )}
      <DevicesPanel
        open={sheet === "devices"}
        onOpenChange={(open) => setSheet(open ? "devices" : null)}
        onCloseAutoFocus={returnFromSheet}
      />
      <NodesPanel
        open={sheet === "nodes"}
        onOpenChange={(open) => setSheet(open ? "nodes" : null)}
        onCloseAutoFocus={returnFromSheet}
      />
      {sheet === "integrations" && <Suspense fallback={null}><IntegrationsDialog open onOpenChange={open => setSheet(open ? "integrations" : null)} onCloseAutoFocus={returnFromSheet} /></Suspense>}
      {sheet === "issues" && <Suspense fallback={null}><IssuesDialog close={() => setSheet(null)} onCloseAutoFocus={returnFromSheet} /></Suspense>}
      <Dialog open={help} onOpenChange={setHelp}>
        <DialogContent
          className="max-h-[90dvh] overflow-auto sm:max-w-lg"
          onCloseAutoFocus={returnFromHelp}
        >
          <DialogHeader>
            <DialogTitle>Keyboard shortcuts</DialogTitle>
            <DialogDescription>
              Search shortcuts also work while typing. Text fields, editors and terminals keep their
              own Undo. Mod is Command on Mac, Ctrl elsewhere. Outside a Mac, a browser tab closes on Ctrl+W
              before the page sees the key, so it deletes words only where Caudra is installed as an app.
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
            {FIELD_KEYS.map(([label, keys]) => (
              <div key={label} className="flex items-center justify-between gap-4">
                <dt>{label}</dt>
                <dd>
                  <kbd className="rounded border bg-muted px-2 py-1 font-mono text-xs">{keys}</kbd>
                </dd>
              </div>
            ))}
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
    </ShellContext.Provider>
  )
}
