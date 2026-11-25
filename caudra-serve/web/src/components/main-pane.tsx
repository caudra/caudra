import { lazy, Suspense, type ReactNode } from "react"
import type { ChatPlacement } from "@/center/model"
import { ServerText } from "#web/components/server-text"
import { NEW_SESSION } from "#web/components/shell"
import type { NodeId } from "@/lib/node"
import { isSignedIn, serverSummary } from "#web/lib/server-status"
import { useApp } from "@/store"

const SessionStarter = lazy(() => import("#web/sessions/session-starter"))

const SIGN_IN =
  "Run `caudra serve` and open the link it prints to sign in. On another device, open a link `caudra serve pair` prints."

/** A chat tab's frame: what it shows once signed in, kept while the server
 * is unreachable, else how to sign in. */
export function MainPane({ children }: { children: ReactNode }) {
  const connection = useApp((state) => state.connection)
  const signedIn = useApp(isSignedIn)
  const summary = useApp(serverSummary)
  const refusal = useApp((state) => state.refusal)
  if (signedIn) {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {refusal && (
          <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground">
            <ServerText message={refusal} /> You are still signed in.
          </p>
        )}
        {children}
      </div>
    )
  }
  return (
    <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-sm">
      {connection === "signed-out" && (
        <p data-testid="sign-in">
          <ServerText message={refusal ?? SIGN_IN} />
        </p>
      )}
      {summary && <p data-testid="server-summary">{summary}</p>}
    </div>
  )
}

/** A new session tab: where a session starts, which then takes the tab's place. */
export function NewChat({
  placement,
  node,
  instance,
  cwd,
  prompt,
  complete,
}: {
  placement: ChatPlacement
  node?: NodeId
  instance?: string
  cwd?: string
  prompt?: string
  complete?: (session: string) => void
}) {
  const summary = useApp(serverSummary)
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-auto p-6">
      <div className="mx-auto w-full max-w-2xl space-y-5 sm:my-auto">
        <h1 className="text-lg font-semibold">{NEW_SESSION}</h1>
        <Suspense fallback={<p role="status">Loading…</p>}>
          <SessionStarter placement={placement} place={{ node, instance, cwd }} initialText={prompt} autoFocus complete={complete} />
        </Suspense>
        {summary && (
          <p className="text-xs text-muted-foreground" data-testid="server-summary">
            {summary}
          </p>
        )}
      </div>
    </div>
  )
}
