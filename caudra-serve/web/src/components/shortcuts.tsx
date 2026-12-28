import { lazy, Suspense, useContext, useEffect, useMemo, useState, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"
import { useShallow } from "zustand/react/shallow"

import { activeTab, shownSessions } from "@/center/model"
import { NEW_FILE } from "#web/center/new-tab-items"
import { NEW_PICKER_TITLE, NewTabPicker } from "#web/center/new-tab-picker"
import { newChatTab, useChatActions, useTabBindings } from "#web/center/tab-menu"
import { ASK_KEYS } from "#web/chat/attention"
import { cite } from "#web/chat/cite"
import { CITE_KEYS, citedRange } from "#web/chat/cite-source"
import { hasTodos, TOGGLE_TODOS } from "@/chat/todos/model"
import { showTodoSheet, todoSource, useTodoPanel } from "#web/chat/todos/panel-setting"
import { useDocumentTitle } from "#web/components/document-title"
import { Notice } from "#web/components/surfaces/notice"
import { Sticky } from "#web/components/surfaces/sticky"
import { RestartServerDialog, SettingsDialog, settingsActions, useDestinations } from "#web/components/settings-menu"
import { SettingsNavigation, type SettingsPanel } from "#web/fleet/navigation"
import { NEW_SESSION, ShellContext, type Shell } from "#web/components/shell"
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "#web/components/ui/dialog"
import { useSidebar } from "#web/components/ui/sidebar"
import { requestDocsSearch } from "#web/docs/links"
import { useDocsNavigation } from "#web/docs/navigation"
import type { FleetAddress } from "#web/fleet/layout"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { isSignedIn } from "#web/lib/server-status"
import {
  altLetterContext,
  CHAT_KEYS,
  dispatchKey,
  EDITOR_KEYS,
  editorContext,
  keyContext,
  NEW_TAB_KEYS,
  RESERVED_KEYS,
  SHELL_KEYS,
  shellContext,
  standalone,
  type Keybinding,
} from "#web/lib/keybindings"
import { WebhooksPanel } from "#web/webhooks/webhooks-panel"
import type { ReviewKind } from "@/attention/issues"
import { useAttention } from "#web/attention/context"
import { AttentionProvider } from "#web/attention/provider"
import { OverviewSheet } from "#web/attention/overview"
import { InboxPanel } from "#web/inbox/inbox-panel"
import { MESSAGING_PATH } from "#web/messaging/search"
import { WatchSheet } from "#web/watch/watch-sheet"
import { usePanelToggle } from "#web/media/new-artifacts"
import { useLeaveFleet, useSpacePageShown } from "#web/router"
import { SELF_NODE } from "@/lib/node"
import type { ListedSession } from "@/sessions/api"
import { openChildOf, StoreContext, useApp } from "@/store"
import { undoHistory } from "@/lib/undo"
import { undoFailed } from "#web/lib/toast"
import type { PaletteAction } from "#web/palette/palette"
import { recordVisit } from "@/sessions/visits"
import { shownOrder, stepped } from "@/sessions/organization"
import { RENAME_KEY } from "#web/sessions/rename-form"
import { ARCHIVE_KEY } from "#web/sessions/session-row"
import { organizedIn, useOrganized } from "@/sessions/use-organized"
import type { PickerKind } from "#web/workbench/picker"
import { useIntegrations } from "#web/integrations/use-integrations"
import { useOpenPullRequests } from "#web/integrations/change-requests/open"
import { searchNoun } from "#web/integrations/change-requests/search-model"
import { issueConnections, sameHost } from "@/integrations/connection"
import { useOpenInTab } from "#web/workbench/open"
import { useBoardWorktree, useWorktree, worktreeRefOf } from "#web/workbench/use-worktree"
import { CHANGE_LANGUAGE } from "#web/workbench/language-names"
import { useWordWrap } from "#web/workbench/word-wrap-setting"
import { useLeaveGuard } from "#web/components/leave-guard"
import { DELETE_WORD_KEY, deleteWordOnCtrlW } from "#web/lib/word-delete"
import { followInboxRequests, openedForInbox } from "#web/push/open-inbox"

const WorkbenchPicker = lazy(() => import("#web/workbench/picker"))
const Palette = lazy(() => import("#web/palette/palette"))
const ProviderAccountsPanel = lazy(() => import("#web/provider-accounts/panel"))
const IssuesDialog = lazy(() => import("#web/integrations/issues/dialog"))
const NEW_TAB_LABEL = `${NEW_PICKER_TITLE}…`
/** Bindings the palette leaves out: itself, and the other keys of one action. */
const PALETTE_SKIPS = new Set(["palette", "new-tab-alt", "new-tab-app"])
/** Bindings that work on a fleet page as they are, or decide themselves whether to leave it. Any other returns to the
 * workspace first. */
const FLEET_BINDINGS = new Set(["help", "palette", "cite"])
/** What the keyboard does on a focused sidebar row, on a question, or in a text field, beside the shell's keys. */
const FIELD_KEYS: [string, [string, string][]][] = [
  ["Sidebar", [
    ["Move between sessions", "↑ / ↓ / home / end"],
    ["Rename focused session", RENAME_KEY.toLowerCase()],
    ["Archive focused session", ARCHIVE_KEY],
    ["Select sessions to archive together", "shift or mod click"],
    ["Reorder focused pin", "alt+shift+↑ / ↓"],
  ]],
  ["Questions", [
    ["Ask a side question about the shown question", ASK_KEYS.about.label.toLowerCase()],
    ["Answer a question later, or show the next deferred one", ASK_KEYS.later.label.toLowerCase()],
    ["Write a note on the focused question", ASK_KEYS.note.label.toLowerCase()],
    ["Stop the agent that asked the focused question", ASK_KEYS.stop.label.toLowerCase()],
    ["Dismiss the focused question, or put deferred ones aside", ASK_KEYS.dismiss.label.toLowerCase()],
  ]],
  ["Text fields", [["Delete the word before the cursor", DELETE_WORD_KEY]]],
]
const MOD = /\bmod\b/g
const SESSION_BINDINGS = new Set(["next-session", "previous-session", "next-needing"])
const EDITING_BINDINGS = new Set(["word-wrap", "todos", "cite"])
export const SHORTCUTS_DETAIL = "Search shortcuts also work while typing."
export const SHORTCUT_CAVEATS =
  "Text fields, editors and terminals keep their own Undo. Outside a Mac, a browser tab closes on Ctrl+W before the page sees it, so Ctrl+W deletes words only in the installed app."

function sectionOf(binding: Keybinding, tabs: ReadonlySet<string>): string {
  if (!binding.run) return "Reserved"
  if (tabs.has(binding.id)) return "Tabs"
  if (SESSION_BINDINGS.has(binding.id)) return "Sessions"
  if (EDITING_BINDINGS.has(binding.id)) return "Chat and editor"
  return "General"
}

function bySection(bindings: Keybinding[], tabs: ReadonlySet<string>): [string, Keybinding[]][] {
  const sections = new Map<string, Keybinding[]>()
  for (const binding of bindings) {
    const title = sectionOf(binding, tabs)
    sections.set(title, [...(sections.get(title) ?? []), binding])
  }
  return [...sections]
}

/** A key combination such as `mod+shift+f`, one key cap per key, with Mod spelled as this platform does. */
function Kbd({ keys }: { keys: string }) {
  const mac = /Mac|iPhone|iPad/.test(navigator.platform)
  return (
    <kbd className="inline-flex flex-wrap items-center justify-end gap-0.5 font-mono text-xs">
      {keys.replace(MOD, mac ? "⌘" : "ctrl").split("+").map((key, index) => (
        <span key={index} className="rounded border border-b-2 bg-muted px-1.5 py-0.5">{key}</span>
      ))}
    </kbd>
  )
}

function KeySection({ title, rows }: { title: string; rows: [string, string][] }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <Sticky className="-mx-4 -mt-0.5 -mb-1.25 px-4 pt-0.5 pb-1">
        <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h3>
      </Sticky>
      <dl className="flex flex-col gap-1.5 text-sm">
        {rows.map(([label, keys]) => (
          <div key={label} className="flex items-center justify-between gap-4">
            <dt>{label}</dt>
            <dd className="shrink-0"><Kbd keys={keys} /></dd>
          </div>
        ))}
      </dl>
    </section>
  )
}

/** Names the page in the browser tab's title apart from the shortcuts, so
 * what the title reads, the sessions and the shown tab, redraws only this. */
function PageTitle() {
  useDocumentTitle(useOrganized().needs.length)
  return null
}

/** Marks the sessions the shown tabs hold as seen, apart from the
 * shortcuts, so a tab switch redraws only this. */
function SeenSessions() {
  const seeSession = useApp((state) => state.seeSession)
  const shown = useApp(useShallow((state) => shownSessions(state.center)))
  useEffect(() => {
    for (const id of shown) seeSession(id)
  }, [shown, seeSession])
  return null
}

function ShownGroupPicker({ close }: { close: () => void }) {
  const activeGroup = useApp((state) => state.center.activeGroup)
  return <NewTabPicker group={activeGroup} close={close} />
}

/** The palette's actions read what the page shows only while it is open, so
 * a tab switch or a worktree change leaves the shortcuts undrawn. */
function ShellPalette({ close, bindings, shell }: { close: () => void; bindings: Keybinding[]; shell: Shell }) {
  const online = useApp((state) => state.connection === "online")
  const pages = useDestinations()
  const attention = useAttention()
  const show = useContext(SettingsNavigation)!
  const activeGroup = useApp((state) => state.center.activeGroup)
  const openUntitled = useApp((state) => state.openUntitled)
  const shownTab = useApp((state) => activeTab(state.center))
  const editorShown = useApp((state) => ["file", "untitled"].includes(state.center.tabs[activeTab(state.center)]?.kind ?? ""))
  const chooseLanguage = useApp((state) => state.setChoosingLanguage)
  const chatActions = useChatActions(online)
  const worktree = useWorktree()
  const boardTree = useBoardWorktree(worktree)
  const openPullRequests = useOpenPullRequests()
  const openInTab = useOpenInTab()
  const { data: integrations } = useIntegrations()
  const leave = useLeaveFleet()
  const inWorkspace = (action: PaletteAction): PaletteAction => ({ ...action, run: () => { leave(); action.run() } })
  const requestsNoun = searchNoun((integrations?.connections ?? []).filter(connection => !worktree?.remote || sameHost(connection.host, worktree.remote.host)).flatMap(connection => {
    const descriptor = integrations?.integrations.find(descriptor => descriptor.id === connection.integration)
    return descriptor?.capabilities.change_requests ? [{ descriptor }] : []
  }))
  return (
    <Palette
      close={close}
      reveal={leave}
      actions={[
        ...bindings
          .filter((binding) => binding.run && !PALETTE_SKIPS.has(binding.id))
          .map((binding) => ({ id: binding.id, label: binding.label, run: binding.run! })),
        ...[
          ...(online ? [{ id: "new-session", label: NEW_SESSION, run: shell.newSession }] : []),
          { id: "new-file", label: NEW_FILE, run: () => openUntitled(activeGroup) },
          ...(editorShown ? [{ id: "change-language", label: CHANGE_LANGUAGE, run: () => chooseLanguage(shownTab) }] : []),
          ...chatActions,
          ...(online && boardTree ? [{ id: "open-board", label: "Open board", run: () => openInTab.board(worktreeRefOf(boardTree)) }] : []),
          ...(online ? [{ id: "pull-requests", label: `${requestsNoun.charAt(0).toUpperCase()}${requestsNoun.slice(1)}s`, run: () => openPullRequests(worktree?.remote ? { host: worktree.remote.host, repo: worktree.remote.path } : undefined) }] : []),
        ].map(inWorkspace),
        { id: "needs-you", label: "Open Needs you", aliases: "attention notifications alerts", run: () => attention.overview() },
        ...settingsActions(shell, online, pages, show).map(action => {
          const mark = attention.marks.get(action.id)
          return mark ? { ...action, label: `${action.label} · ${mark.label}` } : action
        }),
        ...(online && integrations && issueConnections(integrations).length > 0 ? [{ id: "issues", label: "Find an issue", run: shell.openIssues }] : []),
      ]}
    />
  )
}

/** Owns the page's keys and the dialogs they open, and lets `children` open the same ones. */
export function Shortcuts({ children }: { children: ReactNode }) {
  const router = useRouter()
  const store = useContext(StoreContext)!
  const [help, setHelp] = useState(false)
  const [picker, setPicker] = useState<PickerKind | null>(null)
  const [palette, setPalette] = useState(false)
  const [newTab, setNewTab] = useState(false)
  const [filter, setFilter] = useState<string | null>(null)
  const [sheet, setSheet] = useState<SettingsPanel | "attention" | ReviewKind | "provider-accounts" | "webhooks" | "inbox" | "issues" | "restart" | null>(null)
  const returnFromHelp = useFocusReturn(help)
  const returnFromSheet = useFocusReturn(palette || sheet !== null)
  const shell = useMemo<Shell>(() => {
    const show = (to: FleetAddress) => {
      setSheet(null)
      void router.navigate({ to })
    }
    return {
      openPalette: () => setPalette(true),
      newSession: () => {
        const state = store.getState()
        state.openCenterTab(newChatTab(state), { group: state.center.activeGroup, focus: true })
        void router.navigate({ to: "/", search: { panel: "chat" } })
      },
      openHelp: () => setHelp(true),
      openDevices: () => show("/hub/devices"),
      openProviderAccounts: () => setSheet("provider-accounts"),
      openNodes: () => show("/nodes"),
      openSettings: () => {
        setSheet(null)
        void router.navigate({ to: "/nodes/$node/settings", params: { node: SELF_NODE } })
      },
      openIntegrations: () => show("/hub/integrations"),
      openConnect: () => show("/hub/connect"),
      openPush: () => show("/hub/push"),
      openMessaging: (view) => {
        setSheet(null)
        void router.navigate({ to: MESSAGING_PATH, search: { view } })
      },
      openBudget: (space) => {
        setSheet(null)
        void router.navigate({ to: "/spaces/$space/limits", params: { space }, search: { edit: "budget" } })
      },
      openWebhooks: () => setSheet("webhooks"),
      openInbox: () => setSheet("inbox"),
      openIssues: () => setSheet("issues"),
      askRestart: () => setSheet("restart"),
    }
  }, [store, router])
  const leave = useLeaveFleet()
  const { toggle: togglePanel } = usePanelToggle()
  const docs = useDocsNavigation()
  const { toggleSidebar } = useSidebar()
  const online = useApp((state) => state.connection === "online")
  const signedIn = useApp(isSignedIn)
  const active = useApp((state) => state.activeSessionId)
  const open = useApp((state) => state.open)
  const addContext = useApp((state) => state.addContext)
  const tabBindings = useTabBindings()
  const tabIds = new Set(tabBindings.map((binding) => binding.id))
  const [wordWrap, setWordWrap] = useWordWrap()
  const [todoPanel, setTodoPanel] = useTodoPanel()
  const shownChild = useApp((state) => (active === null ? null : openChildOf(state, active)))
  const todosShown = useApp((state) => active !== null && hasTodos(state.sessions[active], shownChild))
  const phone = usePhoneLayout()
  const spacePage = useSpacePageShown()
  useLeaveGuard()
  useEffect(() => {
    window.addEventListener("keydown", deleteWordOnCtrlW)
    return () => window.removeEventListener("keydown", deleteWordOnCtrlW)
  }, [])
  useEffect(() => {
    if (openedForInbox(window.location.search)) {
      setSheet("inbox")
      window.history.replaceState(window.history.state, "", window.location.pathname)
    }
    return followInboxRequests(navigator.serviceWorker, () => setSheet("inbox"))
  }, [])
  const step = (rows: ListedSession[], direction: -1 | 1) => {
    const row = stepped(rows, active, direction)
    if (row !== null) open(row)
  }
  const next = (direction: -1 | 1) => step(shownOrder(organizedIn(store.getState())), direction)
  useEffect(() => {
    if (active) recordVisit(localStorage, active)
  }, [active])
  const mac = /Mac|iPhone|iPad/.test(navigator.platform)
  const keys: Keybinding[] = [
    {
      id: "new-tab",
      keys: NEW_TAB_KEYS.ctrl,
      label: NEW_TAB_LABEL,
      when: shellContext,
      run: () => setNewTab(true),
    },
    {
      id: "new-tab-alt",
      keys: NEW_TAB_KEYS.alt,
      label: `${NEW_TAB_LABEL} in a browser tab`,
      when: (context) => altLetterContext(context, mac),
      run: () => setNewTab(true),
    },
    {
      id: "new-tab-app",
      keys: NEW_TAB_KEYS.app,
      label: `${NEW_TAB_LABEL} in the installed app`,
      when: (context) => standalone() && !context.terminal && !context.dialog,
      run: () => setNewTab(true),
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
      run: togglePanel,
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
      run: () => step(organizedIn(store.getState()).needs, 1),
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
      id: "todos",
      keys: CHAT_KEYS.todos,
      label: TOGGLE_TODOS,
      when: (context) => todosShown && altLetterContext(context, mac),
      run: () => (phone ? showTodoSheet(todoSource(active!, shownChild)) : setTodoPanel(!todoPanel)),
    },
    {
      id: "cite",
      keys: CITE_KEYS,
      label: "Cite selection",
      when: (context) => {
        if (context.terminal || context.dialog) return false
        const cited = citedRange()
        return cited !== null && (cited.destination !== null || active !== null)
      },
      run: () => {
        const cited = citedRange()
        if (cited?.destination) {
          cited.destination(cited.context)
          return
        }
        leave()
        if (active) cite(addContext, active, cited?.context)
      },
    },
    ...tabBindings,
    ...RESERVED_KEYS.filter((binding) => binding.id !== "quick-open").map((binding) => ({
      ...binding,
      when: shellContext,
    })),
  ]
  const bindings = keys.map((binding) => {
    const run = binding.run
    return run && !FLEET_BINDINGS.has(binding.id) && !(spacePage && binding.id === "sidebar") ? { ...binding, run: () => { leave(); run() } } : binding
  })
  useEffect(() => {
    const handle = (event: KeyboardEvent) =>
      dispatchKey(event, bindings, keyContext(event.target, online), mac)
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [bindings, online, mac])
  useEffect(() => {
    if (!signedIn) setSheet(null)
  }, [signedIn])
  const reviewKind = sheet === "budget" || sheet === "held" || sheet === "commission" || sheet === "commission_failed" || sheet === "work_review" ? sheet : undefined
  return (
    <ShellContext.Provider value={shell}>
      <AttentionProvider show={group => { setFilter(group ?? null); setSheet("attention") }} close={() => setSheet(null)} review={setSheet}>
      {sheet === "attention" && <OverviewSheet filter={filter} close={() => setSheet(null)} onCloseAutoFocus={returnFromSheet} />}
      <SettingsNavigation.Provider value={setSheet}>
        {children}
        {palette && (
          <Suspense fallback={null}>
            <ShellPalette close={() => setPalette(false)} bindings={bindings} shell={shell} />
          </Suspense>
        )}
        {(sheet === "preferences" || sheet === "manage") && (
          <SettingsDialog panel={sheet} close={() => setSheet(null)} onCloseAutoFocus={returnFromSheet} />
        )}
      </SettingsNavigation.Provider>
      {newTab && <ShownGroupPicker close={() => setNewTab(false)} />}
      {picker && (
        <Suspense fallback={null}>
          <WorkbenchPicker kind={picker} close={() => setPicker(null)} />
        </Suspense>
      )}
      <WebhooksPanel
        open={sheet === "webhooks"}
        onOpenChange={(open) => setSheet(open ? "webhooks" : null)}
        onCloseAutoFocus={returnFromSheet}
      />
      <InboxPanel
        open={sheet === "inbox" || reviewKind !== undefined}
        {...(reviewKind && { initialKind: reviewKind })}
        onOpenChange={(open) => setSheet(open ? "inbox" : null)}
        onCloseAutoFocus={returnFromSheet}
        openMessaging={() => shell.openMessaging("inbox")}
      />
      <RestartServerDialog open={sheet === "restart"} onOpenChange={(open) => setSheet(open ? "restart" : null)} onCloseAutoFocus={returnFromSheet} />
      <WatchSheet />
      <PageTitle />
      <SeenSessions />
      {sheet === "issues" && <Suspense fallback={null}><IssuesDialog close={() => setSheet(null)} onCloseAutoFocus={returnFromSheet} /></Suspense>}
      {sheet === "provider-accounts" && <Suspense fallback={null}><ProviderAccountsPanel close={() => setSheet(null)} onCloseAutoFocus={returnFromSheet} openNodes={shell.openNodes} openNode={(node) => { setSheet(null); void router.navigate({ to: "/nodes/$node/providers", params: { node } }) }} /></Suspense>}
      <Dialog open={help} onOpenChange={setHelp}>
        <DialogContent
          className="sm:max-w-lg"
          onCloseAutoFocus={returnFromHelp}
        >
          <DialogHeader>
            <DialogTitle>Keyboard shortcuts</DialogTitle>
            <DialogDescription>{SHORTCUTS_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-5">
            {bySection(bindings, tabIds).map(([title, shown]) => (
              <KeySection key={title} title={title} rows={shown.map((binding) => [binding.label, binding.keys])} />
            ))}
            {FIELD_KEYS.map(([title, rows]) => <KeySection key={title} title={title} rows={rows} />)}
            <Notice tone="info">{SHORTCUT_CAVEATS}</Notice>
          </DialogBody>
        </DialogContent>
      </Dialog>
      </AttentionProvider>
    </ShellContext.Provider>
  )
}
