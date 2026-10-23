import { ServerText } from "@/components/server-text"
import { serverSummary } from "@/lib/server-status"
import { useShell } from "@/store"

const SIGN_IN = "Run `caudra serve` and open the link it prints to sign in."

export function MainPane() {
  const connection = useShell((state) => state.connection)
  const summary = useShell(serverSummary)
  const refusal = useShell((state) => state.refusal)
  return (
    <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-sm">
      {connection === "signed-out" && (
        <p data-testid="sign-in">
          <ServerText message={refusal ?? SIGN_IN} />
        </p>
      )}
      {summary && <p data-testid="server-summary">{summary}</p>}
      {connection === "online" && (
        <>
          <p className="text-muted-foreground">Sessions will open here.</p>
          {refusal && (
            <p role="status" className="text-muted-foreground">
              <ServerText message={refusal} /> You are still signed in.
            </p>
          )}
        </>
      )}
    </div>
  )
}
