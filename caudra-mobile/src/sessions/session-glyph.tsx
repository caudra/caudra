import { needsUser, type Attention } from "@/sessions/organization"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** How a session stands at a glance, as the web's session list marks it: what it waits on, that it works or finished unseen, else a pin where it is pinned. */
export function SessionGlyph({ pill, pinned }: { pill: Attention | null; pinned?: boolean }) {
  if (pill === null) return pinned ? <Icon testID="session-pinned" icon={icons.pin} size="sm" className="text-muted-foreground" /> : null
  return <Icon testID={`session-glyph-${pill}`} icon={icons.attention[pill]} size="sm" className={needsUser(pill) ? "text-destructive" : "text-primary"} />
}
