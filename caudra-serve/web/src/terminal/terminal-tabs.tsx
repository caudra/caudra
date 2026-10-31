import { PlusIcon, SquareTerminalIcon, XIcon } from "lucide-react"
import { useEffect } from "react"

import { Button } from "@/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { baseName } from "@/lib/paths"
import { useApp } from "@/store"
import { newTerminalDirectory } from "@/lib/session-directory"
import type { TerminalInfo } from "@/terminal/api"
import { TerminalView } from "@/terminal/terminal-view"

const EMPTY_TAB = "empty"
export const EXITED = "Exited"
export const NO_DIRECTORY = "Pick a project or open a session first, so the terminal knows where to start."

export function terminalLabel({ cwd, command }: Pick<TerminalInfo, "cwd" | "command">): string {
  return command ?? baseName(cwd)
}

function tabValue(id: number): string {
  return String(id)
}

export function TerminalTabs({ shown }: { shown: boolean }) {
  const terminals = useApp((state) => state.terminals)
  const view = useApp((state) => state.view)
  const error = useApp((state) => state.terminalError)
  const directory = useApp(newTerminalDirectory)
  const refreshTerminals = useApp((state) => state.refreshTerminals)
  const openTerminal = useApp((state) => state.openTerminal)
  const closeTerminal = useApp((state) => state.closeTerminal)
  const showTerminal = useApp((state) => state.showTerminal)
  useEffect(() => {
    void refreshTerminals()
  }, [refreshTerminals])
  const value = view.kind === "chat" ? EMPTY_TAB : tabValue(view.id)
  const pick = (picked: string) => showTerminal(Number(picked))
  return (
    <Tabs value={value} onValueChange={pick} activationMode="manual" className="min-h-0 min-w-0 flex-1 gap-0">
      <div className="flex items-center gap-1 overflow-x-auto border-b px-2" data-testid="main-tabs">
        <TabsList variant="line">
          {terminals.map((terminal) => (
            <TabsTrigger
              key={terminal.id}
              value={tabValue(terminal.id)}
              data-testid="terminal-tab"
              data-exited={terminal.exited}
            >
              <SquareTerminalIcon aria-hidden />
              <span className="max-w-48 truncate">{terminalLabel(terminal)}</span>
              {terminal.exited && <span className="text-xs text-muted-foreground">{EXITED}</span>}
            </TabsTrigger>
          ))}
        </TabsList>
        {view.kind === "terminal" && (
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label="Close terminal"
            title="Close terminal"
            onClick={() => void closeTerminal(view.id)}
            data-testid="close-terminal"
          >
            <XIcon />
          </Button>
        )}
        <Button
          size="sm"
          variant="ghost"
          disabled={directory === null}
          title={directory ?? NO_DIRECTORY}
          onClick={() => directory !== null && void openTerminal(directory)}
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
        <p className="text-muted-foreground">{directory === null ? NO_DIRECTORY : "Start a terminal in this session's project."}</p>
      </TabsContent>
      {terminals.map((terminal) => (
        <TabsContent
          key={terminal.id}
          value={tabValue(terminal.id)}
          forceMount
          className="flex min-h-0 min-w-0 flex-col data-[state=inactive]:hidden"
          data-testid="terminal-pane"
        >
          <TerminalView id={terminal.id} shown={shown && value === tabValue(terminal.id)} />
        </TabsContent>
      ))}
    </Tabs>
  )
}
