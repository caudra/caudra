import { useState } from "react"
import { HistoryIcon } from "lucide-react"

import type { AppRevision } from "@/apps/api"
import { useRollback } from "@/headless/use-apps"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import {
  AlertDialog,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { When } from "./parts"
import { shortDigest } from "./runs"

export const ACTIVE = "Active"
export const ROLL_BACK = "Roll back"
export const CANCEL = "Cancel"
export const ROLLBACK_DETAIL = "The app runs this revision's code again. Its state stays as it is now."
export const WIDENS_TITLE = "This revision reaches more than the active one"
export const WIDENS_DETAIL = "Rolling back gives this revision the access below. Roll back only if you trust it with that access."
export const CONNECTIONS_USED = "Connections it uses"

export function rollbackTitle(revision: string): string {
  return `Roll back to ${shortDigest(revision)}?`
}

/** The app's revisions, newest first, the active one marked, and a rollback to any other that asks first, and asks
 * again with what it grants when the server says the revision reaches more. */
export function RevisionsSection({ app, active, revisions, done }: { app: string; active: string; revisions: AppRevision[]; done: () => void }) {
  const rollback = useRollback(app, active, done)
  const [chosen, setChosen] = useState<string | null>(null)
  const { view } = rollback
  return (
    <div className="flex flex-col gap-3" data-testid="app-revisions">
      {view.state === "failed" && (
        <Notice tone="danger" role="alert" data-testid="rollback-failed">
          {view.message}
        </Notice>
      )}
      <ul className="flex flex-col gap-2">
        {revisions.map((revision) => (
          <ListCard
            key={revision.revision}
            icon={HistoryIcon}
            title={<code title={revision.revision}>{shortDigest(revision.revision)}</code>}
            pills={revision.active && <StatusPill size="sm" tone="ok" label={ACTIVE} />}
            meta={
              <>
                <span>
                  Published <When at={revision.published_at} />
                </span>
                <span>· state version {revision.state_version}</span>
              </>
            }
            aside={
              !revision.active && (
                <Button
                  size="sm"
                  variant="outline"
                  className="pointer-coarse:min-h-11"
                  disabled={view.state === "busy"}
                  onClick={() => setChosen(revision.revision)}
                  data-testid="rollback"
                >
                  {ROLL_BACK}
                </Button>
              )
            }
            data-testid="revision"
            data-revision={revision.revision}
          />
        ))}
      </ul>
      <ConfirmAction
        open={chosen !== null}
        onOpenChange={(open) => open || setChosen(null)}
        title={chosen === null ? ROLL_BACK : rollbackTitle(chosen)}
        detail={ROLLBACK_DETAIL}
        confirm={ROLL_BACK}
        destructive={false}
        onConfirm={() => chosen !== null && rollback.start(chosen)}
        testId="rollback-confirm"
      />
      {view.state === "confirm" && (
        <AlertDialog open onOpenChange={(open) => open || rollback.dismiss()}>
          <AlertDialogContent data-testid="rollback-widens" className="sm:max-w-lg">
            <AlertDialogHeader>
              <AlertDialogTitle>{WIDENS_TITLE}</AlertDialogTitle>
              <AlertDialogDescription>{WIDENS_DETAIL}</AlertDialogDescription>
            </AlertDialogHeader>
            <pre className="max-h-48 overflow-auto rounded-md bg-muted p-2 font-mono text-xs whitespace-pre-wrap break-all" data-testid="rollback-context">
              {view.request.context}
            </pre>
            {view.request.connections.length > 0 && (
              <div className="flex flex-col gap-1 text-sm">
                <p className="font-medium">{CONNECTIONS_USED}</p>
                <ul className="flex flex-col gap-1">
                  {view.request.connections.map((connection) => (
                    <li key={connection.role} className="rounded-md border px-2 py-1">
                      <span className="font-medium">{connection.label}</span> ({connection.service}) as {connection.identity}
                      <span className="block text-xs text-muted-foreground">
                        Role {connection.role}: {connection.methods.join(", ")}
                      </span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            <AlertDialogFooter>
              <Button variant="outline" onClick={rollback.dismiss}>
                {CANCEL}
              </Button>
              <Button onClick={rollback.approve} data-testid="rollback-approve">
                {ROLL_BACK}
              </Button>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}
    </div>
  )
}
