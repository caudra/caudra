import {
  BellIcon,
  CopyIcon,
  FileDiffIcon,
  FileIcon,
  FolderOpenIcon,
  GitMergeIcon,
  KeyboardIcon,
  MonitorIcon,
  PanelRightIcon,
  PencilIcon,
  PinIcon,
  PinOffIcon,
  SquareSplitHorizontalIcon,
  SquareSplitVerticalIcon,
  SquareTerminalIcon,
  XIcon,
  type LucideIcon,
} from "lucide-react"
import { Fragment, useContext, useState, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"
import { toast } from "sonner"

import { bulkTargets, closeWaits, plural, useCloseTabs } from "#web/center/close-tabs"
import { CenterContext } from "#web/center/context"
import {
  activeTab,
  browserProjectKey,
  groupOf,
  groupOrder,
  HOME_TAB,
  isPinned,
  MAX_GROUPS,
  pinnedCount,
  tabId,
  worktreeKey,
  type CenterTab,
  type CloseScope,
  type DiffTarget,
  type Edge,
  type GroupId,
  type TabId,
} from "@/center/model"
import { tabAttacher } from "@/media/editors"
import { previewKind, type PreviewKind } from "@/media/model"
import { menuParts, type MenuKind } from "#web/components/ui/menu-parts"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { copy } from "#web/lib/clipboard"
import { EDITOR_KEYS, shellContext, TAB_KEYS, type Keybinding } from "#web/lib/keybindings"
import { RENAME_SESSION } from "@/sessions/rename"
import { fileMentions } from "@/sessions/send-to"
import type { WorktreeFile } from "@/sessions/source"
import { SessionMenuFor } from "#web/sessions/send-to-session"
import { MENTIONS } from "#web/sessions/use-send-to"
import { nodeOf, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { newTerminalDirectory, newTerminalNode } from "#web/lib/session-directory"
import { usePanel } from "#web/router"
import { OPEN_IN_TERMINAL } from "#web/chat/chat-actions"
import { LOADING_SESSION } from "#web/chat/chat-pane"
import { newTerminalRefusal, StoreContext, terminalKey, terminalRefusal, useApp, type AppState } from "@/store"
import { MODE_SETTINGS, type ModeSetting } from "@/terminal/adapt"
import { PREDICT_SETTINGS, type PredictSetting } from "@/terminal/predict"
import { hostedWorkbench, useHostedWorkbench } from "#web/workbench/editors"
import { MINIMAP } from "#web/workbench/minimap-button"
import { useMinimap } from "#web/workbench/minimap-setting"
import { useIntelPreferences } from "@/intel/settings"
import { OPEN_IN_MERGE_EDITOR, useOpenInTab } from "#web/workbench/open"
import { compareTitle, tabCompareItem } from "@/workbench/compare"
import { CompareItems } from "#web/workbench/compare-selection"
import type { GitStatus } from "@/workbench/schema"
import { findWorktree, keyOf, useWorktree } from "#web/workbench/use-worktree"
import { useWordWrap } from "#web/workbench/word-wrap-setting"
import { WRAP } from "#web/workbench/wrap-button"

const DRAWING_KIND: PreviewKind = "drawing"

export const NOTIFY_ME = "Notify me when terminals ring"
export const NEW_TERMINAL_HERE = "New terminal here"
export const LOCAL_ECHO = "Local echo"
export const PREDICT_LABELS: Record<PredictSetting, string> = {
  adaptive: "On slow connections",
  always: "Always",
  never: "Never",
}
export const SCREEN_UPDATES = "Screen updates"
export const MODE_LABELS: Record<ModeSetting, string> = {
  adaptive: "On slow connections",
  raw: "Every byte",
  sync: "Latest screen",
}
export const KEEP_OPEN = "Keep open"
export const CLOSE_TAB = "Close tab"
export const SKIPS_PINNED = "Skips pinned tabs"
export const COPY_PATH = "Copy path"
export const COPY_RELATIVE_PATH = "Copy relative path"
export const REVEAL_IN_FILES = "Reveal in Files"
export const PIN_TAB = "Pin tab"
export const UNPIN_TAB = "Unpin tab"
export const NEW_CHAT = "New session"
export const NEW_CHAT_TAB = "New session tab"
export const NEW_CHAT_BESIDE = "New session to the side"
export const HOME_LABEL = "Home"
export const OPEN_HOME = "Open Home"
export const CLOSE_CHAT_TAB = "Close chat tab"
const BULK: { scope: CloseScope; label: string }[] = [
  { scope: "others", label: "Close others" },
  { scope: "right", label: "Close to the right" },
  { scope: "saved", label: "Close saved" },
  { scope: "all", label: "Close all" },
]
const SPLITS: { edge: Edge; label: string; icon: LucideIcon }[] = [
  { edge: "right", label: "Split right", icon: SquareSplitHorizontalIcon },
  { edge: "bottom", label: "Split down", icon: SquareSplitVerticalIcon },
  { edge: "left", label: "Split left", icon: SquareSplitHorizontalIcon },
  { edge: "top", label: "Split up", icon: SquareSplitVerticalIcon },
]
const AT_END = Infinity
const NO_MINIMAP = "(max-width: 639px)"
/** Key hints a touch screen has no keyboard for, which would only widen the menu past a phone's edge. */
const KEYS_ONLY = "pointer-coarse:hidden"

interface TabCopy {
  label: string
  /** What the toast says was copied. */
  what: string
  /** Null while it is unknown. */
  text: string | null
  keys?: string
}

function terminalDirectory(state: AppState, id: number, node: NodeId): string | undefined {
  return state.terminalStatus[terminalKey(id, node)]?.cwd ?? state.terminals.find((listed) => listed.id === id && nodeOf(listed) === node)?.cwd
}

/** What a tab's Copy items put on the clipboard. A terminal's path is where
 * its shell last said it was, else where it started. */
function tabCopies(state: AppState, tab: CenterTab): TabCopy[] {
  switch (tab.kind) {
    case "file":
    case "diff":
    case "merge":
    case "merge-preview": {
      const root = hostedWorkbench(worktreeKey(tab))?.worktree.root ?? findWorktree(state, tab)?.root
      return [
        { label: COPY_PATH, what: "Path", text: root === undefined ? null : `${root}/${tab.path}`, keys: TAB_KEYS.copyPath },
        { label: COPY_RELATIVE_PATH, what: "Relative path", text: tab.path, keys: TAB_KEYS.copyRelativePath },
      ]
    }
    case "terminal":
      return [{ label: COPY_PATH, what: "Path", text: terminalDirectory(state, tab.id, tab.node) ?? null, keys: TAB_KEYS.copyPath }]
    case "browser": {
      const page = state.browserPages[browserProjectKey(tab.node, tab.project)]?.find((listed) => listed.id === tab.page)
      return [{ label: "Copy link address", what: "Link", text: page?.url ?? null }]
    }
    case "commit":
      return [{ label: "Copy commit ID", what: "Commit ID", text: tab.id }]
    case "compare":
      return [{ label: "Copy comparison", what: "Comparison", text: compareTitle(tab) }]
    default:
      return []
  }
}

function copyTab(state: AppState, tab: CenterTab, keys: string) {
  const item = tabCopies(state, tab).find((candidate) => candidate.keys === keys)
  if (item?.text) copy(item.text, item.what)
}

/** Which diff shows the changes to `path`: the working tree's, else the staged one. */
function changeTarget(status: GitStatus | null, path: string): DiffTarget | null {
  const has = (entries: { path: string }[] | undefined) => entries?.some((entry) => entry.path === path) ?? false
  if (has(status?.unstaged) || has(status?.untracked) || has(status?.conflicts)) return "working"
  return has(status?.staged) ? "staged" : null
}

/** Whether `id` is its pane's preview, which the next file opened there replaces. */
export function usePreview(id: TabId): boolean {
  return useApp((state) => {
    const group = groupOf(state.center, id)
    return group !== undefined && state.center.groups[group]!.preview === id
  })
}

/** A new chat tab, offering where the focused chat works, or the picked project. */
export function newChatTab(state: AppState): CenterTab {
  const cwd = newTerminalDirectory(state)
  return { kind: "chat-new", nonce: randomId(), node: newTerminalNode(state), ...(cwd === null ? {} : { cwd }) }
}

/** The palette's commands for chat tabs: Home, a new session in the active
 * pane or beside it, and closing the focused chat. */
export function useChatActions(online: boolean): { id: string; label: string; run: () => void }[] {
  const store = useContext(StoreContext)!
  const close = useCloseTabs()
  const focused = useApp((state) => state.center.chat)
  const openChat = (beside: boolean) => {
    const state = store.getState()
    const tab = newChatTab(state)
    const group = state.center.activeGroup
    state.openCenterTab(tab, { group, focus: true })
    if (beside) state.splitCenterTab(tabId(tab), group, "right")
  }
  const openHome = () => store.getState().focusCenterTab(HOME_TAB)
  return [
    { id: "open-home", label: OPEN_HOME, run: openHome },
    ...(online
      ? [
          { id: "new-chat-tab", label: NEW_CHAT_TAB, run: () => openChat(false) },
          { id: "new-chat-beside", label: NEW_CHAT_BESIDE, run: () => openChat(true) },
        ]
      : []),
    ...(focused === null ? [] : [{ id: "close-chat-tab", label: CLOSE_CHAT_TAB, run: () => close([focused]) }]),
  ]
}

/** The shortcuts for the active pane's shown tab. */
export function useTabBindings(): Keybinding[] {
  const store = useContext(StoreContext)!
  const close = useCloseTabs()
  const onShown = (run: (state: AppState, id: TabId, tab: CenterTab) => void) => () => {
    const state = store.getState()
    const id = activeTab(state.center)
    run(state, id, state.center.tabs[id]!)
  }
  return [
    {
      id: "close-tab",
      keys: TAB_KEYS.close,
      label: CLOSE_TAB,
      when: shellContext,
      run: onShown((state, id) => {
        if (!isPinned(state.center, id)) return close([id])
        const unpinned = state.center.groups[state.center.activeGroup]!.recent.find((other) => !isPinned(state.center, other))
        if (unpinned !== undefined) state.focusCenterTab(unpinned)
      }),
    },
    {
      id: "close-all-tabs",
      keys: TAB_KEYS.closeAll,
      label: "Close all unpinned tabs in the pane",
      when: shellContext,
      run: onShown((state, id) => close(bulkTargets(state, id, "all"))),
    },
    {
      id: "pin-tab",
      keys: TAB_KEYS.pin,
      label: "Pin or unpin tab",
      when: shellContext,
      run: onShown((state, id) => (isPinned(state.center, id) ? state.unpinCenterTab(id) : state.pinCenterTab(id))),
    },
    {
      id: "copy-tab-path",
      keys: TAB_KEYS.copyPath,
      label: "Copy tab's path",
      when: shellContext,
      run: onShown((state, _, tab) => copyTab(state, tab, TAB_KEYS.copyPath)),
    },
    {
      id: "copy-tab-relative-path",
      keys: TAB_KEYS.copyRelativePath,
      label: "Copy tab's relative path",
      when: shellContext,
      run: onShown((state, _, tab) => copyTab(state, tab, TAB_KEYS.copyRelativePath)),
    },
  ]
}

/** The tab menu and the pane's actions menu, in groups: close, copy, files,
 * keep and pin, split and move, then a terminal's own items. */
export function TabActionItems({ id, group, kind }: { id: TabId; group: GroupId; kind: MenuKind }) {
  const phone = usePhoneLayout()
  const flat = useContext(CenterContext)?.flat ?? phone
  const { Item, Separator, Shortcut: Hint, Label: Note } = menuParts(kind)
  const store = useContext(StoreContext)!
  const tab = useApp((state) => state.center.tabs[id])
  const lone = useApp((state) => state.center.groups[group]?.tabs.length === 1)
  const others = useApp(useShallow((state) => groupOrder(state.center.root)))
  const counts = useApp(useShallow((state) => BULK.map(({ scope }) => bulkTargets(state, id, scope).length)))
  const pinnedHere = useApp((state) => {
    const current = state.center.groups[group]
    return current !== undefined && current.tabs.slice(0, pinnedCount(current)).some((other) => other !== HOME_TAB)
  })
  const pinned = useApp((state) => isPinned(state.center, id))
  const split = useApp((state) => state.splitCenterTab)
  const move = useApp((state) => state.moveCenterTab)
  const keep = useApp((state) => state.keepCenterTab)
  const pin = useApp((state) => state.pinCenterTab)
  const unpin = useApp((state) => state.unpinCenterTab)
  const preview = usePreview(id)
  const close = useCloseTabs()
  if (tab === undefined) return null
  const home = id === HOME_TAB
  const copies = tabCopies(store.getState(), tab)
  const full = others.length >= MAX_GROUPS
  const sections: ReactNode[] = [
    tab.kind === "file" && <Note className="max-w-72 font-mono text-xs font-normal break-all text-muted-foreground">{tab.path}</Note>,
    <>
      {!home && (
        <Item disabled={closeWaits(tab)} onSelect={() => close([id])}>
          <XIcon />
          {CLOSE_TAB}
          <Hint className={KEYS_ONLY}>{TAB_KEYS.close}</Hint>
        </Item>
      )}
      {BULK.map(({ scope, label }, index) => (
        <Item key={scope} inset disabled={counts[index] === 0} onSelect={() => close(bulkTargets(store.getState(), id, scope))}>
          {label}
          <Hint>
            {plural(counts[index]!, "tab")}
            {scope === "all" && <span className={KEYS_ONLY}>{` · ${TAB_KEYS.closeAll}`}</span>}
          </Hint>
        </Item>
      ))}
      {pinnedHere && <Note inset className="font-normal">{SKIPS_PINNED}</Note>}
    </>,
    copies.length > 0 &&
      copies.map((item) => (
        <Item key={item.label} disabled={item.text === null} onSelect={() => item.text !== null && copy(item.text, item.what)}>
          <CopyIcon />
          {item.label}
          {item.keys && <Hint className={KEYS_ONLY}>{item.keys}</Hint>}
        </Item>
      )),
    (tab.kind === "file" || tab.kind === "diff" || tab.kind === "merge") && <FileItems tab={tab} kind={kind} />,
    tab.kind === "file" && <EditorItems kind={kind} />,
    !home && (
      <>
        {preview && <Item inset onSelect={() => keep(id)}>{KEEP_OPEN}</Item>}
        <Item onSelect={() => (pinned ? unpin(id) : pin(id))}>
          {pinned ? <PinOffIcon /> : <PinIcon />}
          {pinned ? UNPIN_TAB : PIN_TAB}
          <Hint className={KEYS_ONLY}>{TAB_KEYS.pin}</Hint>
        </Item>
      </>
    ),
    !flat && !home && (
      <>
        {SPLITS.map(({ edge, label, icon: Icon }) => (
          <Item key={edge} disabled={lone || full} onSelect={() => split(id, group, edge)}>
            <Icon />
            {label}
          </Item>
        ))}
        {others.map(
          (other, index) =>
            other !== group && (
              <Item key={other} onSelect={() => move(id, other, AT_END)}>
                <PanelRightIcon />
                Move to pane {index + 1}
              </Item>
            )
        )}
      </>
    ),
    tab.kind === "terminal" && <TerminalItems id={tab.id} node={tab.node} kind={kind} />,
    tab.kind === "chat" && <ChatItems sessionId={tab.session} kind={kind} />,
  ]
  return sections
    .filter((section) => section !== false)
    .map((section, index) => (
      <Fragment key={index}>
        {index > 0 && <Separator />}
        {section}
      </Fragment>
    ))
}

/** A file's, a diff's or a merge's place in Files and in Git, and the chat's link to it. */
function FileItems({ tab, kind }: { tab: Extract<CenterTab, { kind: "file" | "diff" | "merge" }>; kind: MenuKind }) {
  const { Item, Separator } = menuParts(kind)
  const { setPanel } = usePanel()
  const reveal = useApp((state) => state.revealInFiles)
  const open = useOpenInTab()
  const current = useWorktree()
  const hosted = useHostedWorkbench(worktreeKey(tab))
  const status = hosted?.workbench.status ?? null
  const changes = tab.kind === "file" ? changeTarget(status, tab.path) : null
  const conflicted = tab.kind !== "merge" && (status?.conflicts.some((entry) => entry.path === tab.path) ?? false)
  const attachDrawing = tabAttacher(tabId(tab))
  const drawing = tab.kind === "file" && previewKind({ filename: tab.path }) === DRAWING_KIND
  const source: WorktreeFile | null = hosted ? { kind: "file", node: tab.node, root: hosted.worktree.root, path: tab.path } : null
  return (
    <>
      <Item
        disabled={current === null || keyOf(current) !== worktreeKey(tab)}
        onSelect={() => {
          reveal(tab, tab.path)
          setPanel("files")
        }}
      >
        <FolderOpenIcon />
        {REVEAL_IN_FILES}
      </Item>
      {changes !== null && <Item onSelect={() => open.diff(tab, tab.path, changes)}><FileDiffIcon />Open changes</Item>}
      {conflicted && <Item onSelect={() => open.merge(tab, tab.path)}><GitMergeIcon />{OPEN_IN_MERGE_EDITOR}</Item>}
      {tab.kind !== "file" && <Item onSelect={() => open.file(tab, tab.path)}><FileIcon />Open file</Item>}
      {source && (attachDrawing || !drawing) && <SessionMenuFor kind={kind} source={source} options={attachDrawing ? undefined : MENTIONS} build={attachDrawing ?? fileMentions(source, [tab.path])} />}
      <Separator />
      <CompareItems target={tabCompareItem(tab)} kind={kind} revision />
    </>
  )
}

/** The editor settings a file's toolbar once held, which every editor shares. */
function EditorItems({ kind }: { kind: MenuKind }) {
  const { CheckboxItem: Item, Shortcut: Hint } = menuParts(kind)
  const [wrap, setWrap] = useWordWrap()
  const [minimap, setMinimap] = useMinimap()
  const [intel, setIntel] = useIntelPreferences()
  const [narrow] = useState(() => matchMedia(NO_MINIMAP).matches)
  return (
    <>
      <Item checked={wrap} onCheckedChange={setWrap}>
        {WRAP}
        <Hint className={KEYS_ONLY}>{EDITOR_KEYS.wordWrap}</Hint>
      </Item>
      {!narrow && <Item checked={minimap} onCheckedChange={setMinimap}>{MINIMAP}</Item>}
      <Item checked={intel.enabled} onCheckedChange={enabled => setIntel({ enabled })}>Code intelligence</Item>
      <Item checked={intel.automaticCompletion} onCheckedChange={automaticCompletion => setIntel({ automaticCompletion })}>Automatic completion</Item>
    </>
  )
}

/** A chat tab's own items: renaming its session, and the session in Caudra's terminal UI. */
function ChatItems({ sessionId, kind }: { sessionId: string; kind: MenuKind }) {
  const { Item } = menuParts(kind)
  const loaded = useApp((state) => state.sessions[sessionId] !== undefined)
  const refusal = useApp((state) => {
    const session = state.sessions[sessionId]
    return session === undefined ? LOADING_SESSION : terminalRefusal(state, session)
  })
  const openInTerminal = useApp((state) => state.openInTerminal)
  const setRenaming = useApp((state) => state.setRenaming)
  return (
    <>
      <Item disabled={!loaded} onSelect={() => setRenaming(sessionId)}>
        <PencilIcon />
        {RENAME_SESSION}
      </Item>
      <Item disabled={refusal !== null} onSelect={() => void openInTerminal(sessionId)}>
        <SquareTerminalIcon />
        {OPEN_IN_TERMINAL}
      </Item>
    </>
  )
}

/** Whether the browser may still be asked to show notifications. */
function mayAskToNotify(): boolean {
  return typeof Notification !== "undefined" && Notification.permission === "default"
}

/** A terminal tab's own items: a new terminal where its shell is, the
 * one-time request to notify when a hidden terminal rings or notifies,
 * when every terminal shows typing before the shell echoes it, and when it
 * shows the latest screen rather than every byte. The terminal's own
 * right-click menu lists them too. */
export function TerminalItems({ id, node, kind }: { id: number; node: NodeId; kind: MenuKind }) {
  const { Item, Sub, SubTrigger, SubContent, RadioGroup, RadioItem } = menuParts(kind)
  const predict = useApp((state) => state.terminalPredict)
  const setPredict = useApp((state) => state.setTerminalPredict)
  const mode = useApp((state) => state.terminalMode)
  const setMode = useApp((state) => state.setTerminalMode)
  const cwd = useApp((state) => terminalDirectory(state, id, node))
  const computer = useApp((state) => state.terminals.find((listed) => listed.id === id && nodeOf(listed) === node)?.computer)
  const refusal = useApp((state) => newTerminalRefusal(state, node))
  const openTerminal = useApp((state) => state.openTerminal)
  const openComputerTerminal = useApp((state) => state.openComputerTerminal)
  const [askToNotify, setAskToNotify] = useState(mayAskToNotify)
  const openHere = async () => {
    if (computer === undefined) {
      if (cwd !== undefined) await openTerminal(cwd, undefined, node)
      return
    }
    const refused = await openComputerTerminal(node, computer)
    if (refused !== null) toast.error(refused.error)
  }
  return (
    <>
      <Item disabled={(computer === undefined && cwd === undefined) || refusal !== null} onSelect={() => void openHere()}>
        <SquareTerminalIcon />
        {NEW_TERMINAL_HERE}
      </Item>
      {askToNotify && (
        <Item onSelect={() => void Notification.requestPermission().finally(() => setAskToNotify(mayAskToNotify()))}>
          <BellIcon />
          {NOTIFY_ME}
        </Item>
      )}
      <Sub>
        <SubTrigger><KeyboardIcon />{LOCAL_ECHO}</SubTrigger>
        <SubContent>
          <RadioGroup value={predict} onValueChange={(value) => setPredict(PREDICT_SETTINGS.find((setting) => setting === value) ?? predict)}>
            {PREDICT_SETTINGS.map((setting) => (
              <RadioItem key={setting} value={setting}>
                {PREDICT_LABELS[setting]}
              </RadioItem>
            ))}
          </RadioGroup>
        </SubContent>
      </Sub>
      <Sub>
        <SubTrigger><MonitorIcon />{SCREEN_UPDATES}</SubTrigger>
        <SubContent>
          <RadioGroup value={mode} onValueChange={(value) => setMode(MODE_SETTINGS.find((setting) => setting === value) ?? mode)}>
            {MODE_SETTINGS.map((setting) => (
              <RadioItem key={setting} value={setting}>
                {MODE_LABELS[setting]}
              </RadioItem>
            ))}
          </RadioGroup>
        </SubContent>
      </Sub>
    </>
  )
}
