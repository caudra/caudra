import { CirclePauseIcon } from "lucide-react"

import { Alert, AlertAction, AlertDescription, AlertTitle } from "#web/components/ui/alert"
import { Button } from "#web/components/ui/button"
import { useSessionHost } from "@/headless/session-host"
import { START_HOST, STOPPED_DETAIL, STOPPED_TITLE } from "@/sessions/hosts"

/** A chat whose host was stopped by hand, which only Start brings back. */
export function StoppedBanner({ sessionId }: { sessionId: string }) {
  const { acting, error, act } = useSessionHost(sessionId)
  return (
    <Alert data-testid="host-stopped">
      <CirclePauseIcon />
      <AlertTitle>{STOPPED_TITLE}</AlertTitle>
      <AlertDescription>
        {STOPPED_DETAIL}
        {error !== null && (
          <p className="text-destructive" role="alert" data-testid="start-host-failed">
            {error}
          </p>
        )}
      </AlertDescription>
      <AlertAction>
        <Button size="sm" variant="outline" disabled={acting !== null} onClick={() => void act("start")} data-testid="start-host">
          {START_HOST}
        </Button>
      </AlertAction>
    </Alert>
  )
}
