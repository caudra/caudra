import { lazy, Suspense, type ReactNode } from "react"
import type { ChatPlacement } from "@/center/model"
import { ServerText } from "@/components/server-text"
import type { NodeId } from "@/lib/node"
import { serverSummary } from "@/lib/server-status"
import { useApp } from "@/store"

const NewSession = lazy(() => import("@/sessions/new-session"))

const SIGN_IN =
  "Run `caudra serve` and open the link it prints to sign in. On another device, open a link `caudra serve pair` prints."

/** A chat tab's frame: what it shows once signed in, else how to sign in. */
export function MainPane({ children }: { children: ReactNode }) {
  const connection = useApp((state) => state.connection)
  const summary = useApp(serverSummary)
  const refusal = useApp((state) => state.refusal)
  if (connection === "online") {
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

/** A new chat tab: where a session starts, which then takes the tab's place. */
export function NewChat({
  placement,
  node,
  instance,
  cwd,
  complete,
}: {
  placement: ChatPlacement
  node?: NodeId
  instance?: string
  cwd?: string
  complete?: (session: string) => void
}) {
  const summary = useApp(serverSummary)
  return (
    <div className="min-h-0 flex-1 overflow-auto p-6" data-testid="new-chat-form">
      <div className="mx-auto max-w-lg space-y-5">
        <div>
          <h1 className="text-lg font-semibold">Start a conversation</h1>
          <p className="mt-1 text-sm text-muted-foreground">Choose where Caudra works and which model to use.</p>
        </div>
        <Suspense fallback={<p role="status">Loading session options…</p>}>
          <NewSession placement={placement} place={{ node, instance, cwd }} complete={complete} />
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
