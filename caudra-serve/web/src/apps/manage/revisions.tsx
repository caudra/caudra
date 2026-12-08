import { lazy, Suspense, useState } from "react"
import { ChevronRightIcon, FileCodeIcon, HistoryIcon } from "lucide-react"
import { cn } from "cn"

import type { AppRevision } from "@/apps/api"
import { shortDigest } from "@/apps/text"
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
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { When } from "./parts"

const RevisionDiff = lazy(() => import("./revision-diff"))

export const ACTIVE = "Active"
export const ROLL_BACK = "Roll back"
export const CANCEL = "Cancel"
export const ROLLBACK_DETAIL = "The app runs this revision's code again. Its state stays as it is now."
export const WIDENS_TITLE = "This revision reaches more than the active one"
export const WIDENS_DETAIL = "Rolling back gives this revision the access below. Roll back only if you trust it with that access."
export const CONNECTIONS_USED = "Connections it uses"
export const CHANGES = "Changes"
export const SOURCE = "Source"
export const COMPARE_WITH = "Compare with"
export const COMPARE_PREVIOUS = "Previous revision"
export const COMPARE_ACTIVE = "Active revision"
export const OLDEST_KEPT = "This is the oldest revision the history keeps, so every file shows as added."
export const AGAINST_ACTIVE = "What rolling back to this revision would change in the active one."
type Base = "previous" | "active"

export function rollbackTitle(revision: string): string {
  return `Roll back to ${shortDigest(revision)}?`
}

export function againstPrevious(revision: string): string {
  return `What this revision changed since ${shortDigest(revision)}, the revision before it.`
}

/** What revision `revision` changed, against the revision before it or, for one that is not active, against the
 * active one. */
function Changes({ app, revision, previous, active }: { app: string; revision: AppRevision; previous: string | null; active: string }) {
  const [base, setBase] = useState<Base>("previous")
  const toActive = base === "active" && !revision.active
  const against = toActive ? active : previous
  return (
    <div className="flex min-w-0 flex-col gap-2 rounded-xl border p-3" data-testid="revision-changes">
      {!revision.active && (
        <ToggleGroup type="single" role="radiogroup" aria-label={COMPARE_WITH} variant="outline" spacing={0} value={base} onValueChange={(value) => value && setBase(value as Base)} className="self-start">
          <ToggleGroupItem value="previous" className="h-8 px-2.5 text-xs pointer-coarse:min-h-11">{COMPARE_PREVIOUS}</ToggleGroupItem>
          <ToggleGroupItem value="active" className="h-8 px-2.5 text-xs pointer-coarse:min-h-11" data-testid="compare-active">{COMPARE_ACTIVE}</ToggleGroupItem>
        </ToggleGroup>
      )}
      <p className="text-xs text-muted-foreground">{toActive ? AGAINST_ACTIVE : against === null ? OLDEST_KEPT : againstPrevious(against)}</p>
      <Suspense fallback={null}>
        <RevisionDiff app={app} head={revision.revision} base={against} />
      </Suspense>
    </div>
  )
}

/** The app's revisions, newest first, the active one marked: what each changed, a way to its source, and a rollback
 * to any other that asks first, and asks again with what it grants when the server says the revision reaches more. */
export function RevisionsSection({ app, active, revisions, done, showSource }: { app: string; active: string; revisions: AppRevision[]; done: () => void; showSource: (revision: string) => void }) {
  const rollback = useRollback(app, active, done)
  const [chosen, setChosen] = useState<string | null>(null)
  const [shown, setShown] = useState<ReadonlySet<string>>(new Set())
  const toggle = (revision: string) =>
    setShown((open) => {
      const next = new Set(open)
      if (!next.delete(revision)) next.add(revision)
      return next
    })
  const { view } = rollback
  return (
    <div className="flex flex-col gap-3" data-testid="app-revisions">
      {view.state === "failed" && (
        <Notice tone="danger" role="alert" data-testid="rollback-failed">
          {view.message}
        </Notice>
      )}
      <ul className="flex flex-col gap-2">
        {revisions.map((revision, index) => (
          <li key={revision.revision} className="flex min-w-0 flex-col gap-2" data-testid="revision" data-revision={revision.revision}>
            <ListCard
              as="div"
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
            >
              <div className="flex flex-wrap gap-1 pt-1">
                <Button size="sm" variant="ghost" className="h-7 px-2 text-xs pointer-coarse:min-h-11" aria-expanded={shown.has(revision.revision)} onClick={() => toggle(revision.revision)} data-testid="revision-changes-toggle">
                  <ChevronRightIcon aria-hidden className={cn("transition-transform motion-reduce:transition-none", shown.has(revision.revision) && "rotate-90")} />
                  {CHANGES}
                </Button>
                <Button size="sm" variant="ghost" className="h-7 px-2 text-xs pointer-coarse:min-h-11" onClick={() => showSource(revision.revision)} data-testid="revision-source">
                  <FileCodeIcon aria-hidden />
                  {SOURCE}
                </Button>
              </div>
            </ListCard>
            {shown.has(revision.revision) && <Changes app={app} revision={revision} previous={revisions[index + 1]?.revision ?? null} active={active} />}
          </li>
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
