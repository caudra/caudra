import { useState } from "react"

import type { ConfirmRequest, Confirmation } from "@/apps/api"
import {
  AlertDialog,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"

export const ALLOW_ONCE = "Allow once"
export const ALWAYS_ALLOW = "Always allow for this app"
export const DECLINE = "Decline"
export const SHOW_ALL = "Show all"
/** The most characters of a call's input the dialog shows before the user asks for the rest. */
export const MAX_INPUT_CHARS = 4000

export function cutNotice(total: number): string {
  return `Showing the first ${MAX_INPUT_CHARS.toLocaleString()} of ${total.toLocaleString()} characters.`
}

/** The call's input in a bounded viewer, cut at first and said so, whole once the user asks. */
function InputViewer({ input }: { input: unknown }) {
  const text = JSON.stringify(input, null, 2) ?? String(input)
  const [whole, setWhole] = useState(text.length <= MAX_INPUT_CHARS)
  return (
    <div className="flex min-h-0 flex-col gap-1 text-sm">
      <p className="font-medium">Input</p>
      <pre className="max-h-48 overflow-auto rounded-md bg-muted p-2 font-mono text-xs whitespace-pre-wrap break-all" data-testid="app-confirm-input">
        {whole ? text : text.slice(0, MAX_INPUT_CHARS)}
      </pre>
      {!whole && (
        <p className="flex items-center gap-2 text-xs text-muted-foreground" data-testid="app-confirm-input-cut">
          {cutNotice(text.length)}
          <Button variant="link" size="sm" className="h-auto p-0 text-xs" onClick={() => setWhole(true)}>
            {SHOW_ALL}
          </Button>
        </p>
      )}
    </div>
  )
}

/** Asks whether app `app` may run a tool that is not read-only, showing what the server says it would touch.
 * The page draws it, so the app's frame cannot draw over it or answer it. */
export function ConfirmDialog({ app, request, answer }: { app: string; request: ConfirmRequest; answer: (confirmation: Confirmation | null) => void }) {
  return (
    <AlertDialog open onOpenChange={(open) => !open && answer(null)}>
      <AlertDialogContent data-testid="app-confirm" className="sm:max-w-lg">
        <AlertDialogHeader>
          <AlertDialogTitle>
            {app} wants to run {request.tool}
          </AlertDialogTitle>
          <AlertDialogDescription>{request.description || "This tool can change data."}</AlertDialogDescription>
        </AlertDialogHeader>
        {request.destructive && <p className="text-sm text-destructive">This tool may delete or overwrite data.</p>}
        {request.connections.length > 0 && (
          <div className="flex flex-col gap-1 text-sm">
            <p className="font-medium">Connections it uses</p>
            <ul className="flex flex-col gap-1" data-testid="app-confirm-connections">
              {request.connections.map((connection) => (
                <li key={connection.role} className="rounded-md border px-2 py-1">
                  <span className="font-medium">{connection.label}</span> ({connection.service}) as {connection.identity}
                  <span className="block text-xs text-muted-foreground">
                    Connection {connection.connection}, role {connection.role}: {connection.methods.join(", ")}
                  </span>
                </li>
              ))}
            </ul>
          </div>
        )}
        <InputViewer input={request.input} />
        <AlertDialogFooter>
          <Button variant="outline" onClick={() => answer(null)}>
            {DECLINE}
          </Button>
          <Button variant="outline" onClick={() => answer("remember")}>
            {ALWAYS_ALLOW}
          </Button>
          <Button variant={request.destructive ? "destructive" : "default"} onClick={() => answer("once")}>
            {ALLOW_ONCE}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
