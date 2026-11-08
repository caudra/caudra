import { lazy, Suspense } from "react"
import { ChatPane } from "@/chat/chat-pane"
import { ServerText } from "@/components/server-text"
import { serverSummary } from "@/lib/server-status"
import { useApp } from "@/store"

const NewSession = lazy(() => import("@/sessions/new-session"))

const SIGN_IN =
  "Run `caudra serve` and open the link it prints to sign in. On another device, open a link `caudra serve pair` prints."

export function MainPane() {
  const connection = useApp((state) => state.connection)
  const summary = useApp(serverSummary)
  const refusal = useApp((state) => state.refusal)
  const active = useApp((state) => state.activeSessionId)
  if (connection === "online") {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {refusal && (
          <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground">
            <ServerText message={refusal} /> You are still signed in.
          </p>
        )}
        {active ? (
          <ChatPane intro={null} />
        ) : (
          <div className="min-h-0 flex-1 overflow-auto p-6">
            <div className="mx-auto max-w-lg space-y-5">
              <div>
                <h1 className="text-lg font-semibold">Start a conversation</h1>
                <p className="mt-1 text-sm text-muted-foreground">
                  Choose where Caudra works and which model to use.
                </p>
              </div>
              <Suspense fallback={<p role="status">Loading session options…</p>}>
                <NewSession />
              </Suspense>
              {summary && (
                <p className="text-xs text-muted-foreground" data-testid="server-summary">
                  {summary}
                </p>
              )}
            </div>
          </div>
        )}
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
