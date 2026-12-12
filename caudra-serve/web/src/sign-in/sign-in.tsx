import { useTransition } from "react"
import { TerminalIcon } from "lucide-react"

import { SIGN_IN, copyCommandLabel } from "@/sign-in/text"
import { useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { CopyValue } from "#web/components/surfaces/copy-value"
import { Button } from "#web/components/ui/button"

export function SignIn() {
  const refusal = useApp((state) => state.refusal)
  const unreachable = useApp((state) => state.connection === "unreachable")
  const retry = useApp((state) => state.retrySignIn)
  const [retrying, startRetry] = useTransition()
  const notice = unreachable ? SIGN_IN.unreachable : refusal
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-auto p-4 sm:p-6">
      <section data-testid="sign-in" className="m-auto w-full max-w-md space-y-5 rounded-xl border bg-card p-5 text-sm text-card-foreground sm:p-6">
        <header className="space-y-1">
          <h1 className="text-lg font-semibold">{SIGN_IN.heading}</h1>
          <p className="text-muted-foreground">{SIGN_IN.intro}</p>
        </header>
        {notice && (
          <div className="space-y-2 rounded-lg border bg-muted/40 p-3">
            <p role="status"><ServerText message={notice} /></p>
            {unreachable && <Button size="sm" variant="outline" disabled={retrying} onClick={() => startRetry(retry)}>{SIGN_IN.retry}</Button>}
          </div>
        )}
        {SIGN_IN.rows.map(({ label, command, hint }) => (
          <div key={command} className="space-y-1.5">
            <h2 className="font-medium">{label}</h2>
            <CopyValue icon={TerminalIcon} value={command} what={SIGN_IN.command} label={copyCommandLabel(command)} />
            <p className="text-xs text-muted-foreground">{hint}</p>
          </div>
        ))}
      </section>
    </div>
  )
}
