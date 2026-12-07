import type { ConfirmRequest, Confirmation } from "@/apps/api"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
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
export const INPUT = "Input"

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
        <div className="flex min-h-0 flex-col gap-1 text-sm">
          <p className="font-medium">{INPUT}</p>
          <div className="max-h-64 overflow-auto rounded-md border" data-testid="app-confirm-input">
            <JsonTree value={request.input} opened />
          </div>
        </div>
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
