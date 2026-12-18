import { lazy, Suspense, type ReactNode } from "react"
import type { ChatPlacement } from "@/center/model"
import { ServerText } from "#web/components/server-text"
import { NEW_SESSION } from "#web/components/shell"
import type { NodeId } from "@/lib/node"
import { SIGN_IN } from "@/sign-in/text"
import { SignIn } from "#web/sign-in/sign-in"
import { isSignedIn, serverSummary } from "#web/lib/server-status"
import { useApp } from "@/store"

const SessionStarter = lazy(() => import("#web/sessions/session-starter"))

/** A chat tab's frame: what it shows once signed in, kept while the server
 * is unreachable, else how to sign in. */
export function MainPane({ children }: { children: ReactNode }) {
  const connection = useApp((state) => state.connection)
  const signedIn = useApp(isSignedIn)
  const refusal = useApp((state) => state.refusal)
  if (signedIn) {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {refusal && (
          <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground">
            <ServerText message={refusal} /> {SIGN_IN.stillSignedIn}
          </p>
        )}
        {children}
      </div>
    )
  }
  return connection === "connecting" ? null : <SignIn />
}

/** A new session tab: where a session starts, which then takes the tab's place. */
export function NewChat({
  placement,
  node,
  cwd,
  prompt,
  complete,
}: {
  placement: ChatPlacement
  node?: NodeId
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
          <SessionStarter placement={placement} place={{ node, cwd }} initialText={prompt} autoFocus offersIncognito={!prompt} complete={complete} />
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
