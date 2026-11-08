import { PlusIcon, SquareTerminalIcon, XIcon } from "lucide-react"
import { useEffect } from "react"
import { useShallow } from "zustand/react/shallow"

import { Button } from "@/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { nodeOf } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { newTerminalDirectory, newTerminalNode } from "@/lib/session-directory"
import {
  linkedMachines,
  newTerminalRefusal,
  nodeLabel,
  servesTerminals,
  shownTerminals,
  terminalKey,
  useApp,
} from "@/store"
import type { TerminalInfo } from "@/terminal/api"
import { TerminalView } from "@/terminal/terminal-view"

const EMPTY_TAB = "empty"
export const EXITED = "Exited"
export const NO_DIRECTORY = "Pick a project or open a session first, so the terminal knows where to start."

export function terminalLabel({ cwd, command }: Pick<TerminalInfo, "cwd" | "command">): string {
  return command ?? baseName(cwd)
}

/** Names the linked machine a terminal runs on; nothing for the server's own. */
function TerminalMachine({ terminal }: { terminal: TerminalInfo }) {
  const label = useApp((state) => (terminal.node === undefined ? null : nodeLabel(state, terminal.node)))
  return label === null ? null : <span className="max-w-24 truncate text-xs text-muted-foreground">{label}</span>
}

export function TerminalTabs({ shown }: { shown: boolean }) {
  const terminals = useApp(useShallow(shownTerminals))
  const view = useApp((state) => state.view)
  const error = useApp((state) => state.terminalError)
  const directory = useApp(newTerminalDirectory)
  const node = useApp(newTerminalNode)
  const refusal = useApp((state) => newTerminalRefusal(state, node))
  const serving = useApp((state) =>
    linkedMachines(state)
      .filter(servesTerminals)
      .map((machine) => machine.id)
      .join(" ")
  )
  const refreshTerminals = useApp((state) => state.refreshTerminals)
  const openTerminal = useApp((state) => state.openTerminal)
  const closeTerminal = useApp((state) => state.closeTerminal)
  const showTerminal = useApp((state) => state.showTerminal)
  useEffect(() => {
    void refreshTerminals()
  }, [refreshTerminals, serving])
  const viewed = view.kind === "terminal" ? terminals.find((terminal) => terminalKey(terminal) === terminalKey(view)) : undefined
  const value = viewed === undefined ? EMPTY_TAB : terminalKey(viewed)
  const pick = (picked: string) => {
    const terminal = terminals.find((listed) => terminalKey(listed) === picked)
    if (terminal !== undefined) showTerminal(terminal.id, nodeOf(terminal))
  }
  const where = refusal ?? directory ?? NO_DIRECTORY
  return (
    <Tabs value={value} onValueChange={pick} activationMode="manual" className="min-h-0 min-w-0 flex-1 gap-0">
      <div className="flex items-center gap-1 overflow-x-auto border-b px-2" data-testid="main-tabs">
        <TabsList variant="line">
          {terminals.map((terminal) => (
            <TabsTrigger
              key={terminalKey(terminal)}
              value={terminalKey(terminal)}
              data-testid="terminal-tab"
              data-exited={terminal.exited}
              data-node={nodeOf(terminal)}
            >
              <SquareTerminalIcon aria-hidden />
              <span className="max-w-48 truncate">{terminalLabel(terminal)}</span>
              <TerminalMachine terminal={terminal} />
              {terminal.exited && <span className="text-xs text-muted-foreground">{EXITED}</span>}
            </TabsTrigger>
          ))}
        </TabsList>
        {viewed !== undefined && (
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label="Close terminal"
            title="Close terminal"
            onClick={() => void closeTerminal(viewed.id, nodeOf(viewed))}
            data-testid="close-terminal"
          >
            <XIcon />
          </Button>
        )}
        <Button
          size="sm"
          variant="ghost"
          disabled={directory === null || refusal !== null}
          title={where}
          onClick={() => directory !== null && refusal === null && void openTerminal(directory, undefined, node)}
          data-testid="new-terminal"
        >
          <PlusIcon />
          New terminal
        </Button>
      </div>
      {error && (
        <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground" data-testid="terminal-status">
          {error}
        </p>
      )}
      <TabsContent value={EMPTY_TAB} className="flex min-h-0 min-w-0 flex-col items-center justify-center gap-2 p-6 text-center text-sm data-[state=inactive]:hidden">
        <SquareTerminalIcon className="size-6 text-muted-foreground" />
        <p>{terminals.length ? "Choose a terminal above." : "No terminals open"}</p>
        <p className="text-muted-foreground">
          {refusal ?? (directory === null ? NO_DIRECTORY : "Start a terminal in this session's project.")}
        </p>
      </TabsContent>
      {terminals.map((terminal) => (
        <TabsContent
          key={terminalKey(terminal)}
          value={terminalKey(terminal)}
          forceMount
          className="flex min-h-0 min-w-0 flex-col data-[state=inactive]:hidden"
          data-testid="terminal-pane"
        >
          <TerminalView id={terminal.id} node={nodeOf(terminal)} shown={shown && value === terminalKey(terminal)} />
        </TabsContent>
      ))}
    </Tabs>
  )
}
