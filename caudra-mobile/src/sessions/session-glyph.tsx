import type { AgentMode } from "@/events/stream"
import { needsUser, type Attention } from "@/sessions/organization"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { Spinning } from "~/ui/spinner"

/** The colour of a working session's spinner, by the mode its agent works in, as the TUI marks them. */
export const MODE_TONES: Record<AgentMode, string> = {
  build: "text-violet-600 dark:text-violet-400",
  plan: "text-pink-600 dark:text-pink-400",
}

/** How a session stands at a glance, as the web's session list marks it: what it waits on, that it works or finished unseen, else a pin where it is pinned. */
export function SessionGlyph({ pill, pinned, mode = "build" }: { pill: Attention | null; pinned?: boolean; mode?: AgentMode }) {
  if (pill === null) return pinned ? <Icon testID="session-pinned" icon={icons.pin} size="sm" className="text-muted-foreground" /> : null
  if (pill === "working") {
    return (
      <Spinning>
        <Icon testID={`session-glyph-working-${mode}`} icon={icons.attention.working} size="sm" className={MODE_TONES[mode]} />
      </Spinning>
    )
  }
  return <Icon testID={`session-glyph-${pill}`} icon={icons.attention[pill]} size="sm" className={needsUser(pill) ? "text-destructive" : "text-primary"} />
}
