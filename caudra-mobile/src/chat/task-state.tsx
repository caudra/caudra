import { stateTone } from "@/lib/state-tone"
import { ACTIVE_STATES, stateText } from "@/orchestration/model"
import { StatusPill } from "~/ui/status-pill"

/** A task's or a run's state as a pill, capitalized like the other pills, live while it runs. */
export function TaskState({ state }: { state: string }) {
  const text = stateText(state)
  return <StatusPill label={text.charAt(0).toUpperCase() + text.slice(1)} tone={stateTone(state)} live={ACTIVE_STATES.has(state)} />
}
