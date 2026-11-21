import { ClockIcon } from "lucide-react"

import { StatusPill } from "#web/components/surfaces/status-pill"
import { countdown } from "#web/lib/countdown"

const SOON_MS = 60_000

/** How long a link or code has left, which turns amber in its last minute. */
export function Expiry({ remaining, testId }: { remaining: number; testId?: string }) {
  return <StatusPill tone={remaining < SOON_MS ? "warn" : "muted"} icon={ClockIcon} label={`Expires in ${countdown(remaining)}`} ticks data-testid={testId} />
}
