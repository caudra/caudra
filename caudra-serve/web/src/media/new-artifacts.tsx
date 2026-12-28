import { createContext, useContext, type ReactNode } from "react"

import { usePhoneLayout } from "#web/hooks/use-mobile"
import { usePanel } from "#web/router"
import { ARTIFACTS_PANEL, CLEARED_ARTIFACT_CHOICE } from "@/media/artifacts"
import { useArtifactAutoOpen } from "./auto-open"

const MOST_COUNTED = 9
const NewArtifacts = createContext<readonly string[]>([])

/** Opens the Artifacts panel on finished results, and tells the page which artifacts are new. */
export function NewArtifactsProvider({ children }: { children: ReactNode }) {
  return <NewArtifacts value={useArtifactAutoOpen(usePhoneLayout())}>{children}</NewArtifacts>
}

/** The ids of the artifacts the agent made or changed in the session shown that the user has not
 * seen yet. */
export function useNewArtifacts(): readonly string[] {
  return useContext(NewArtifacts)
}

/** Opens the right panel, on what is new in Artifacts if anything is, or closes it. */
export function usePanelToggle() {
  const { panel, setPanel } = usePanel()
  const unseen = useNewArtifacts()
  const closed = panel === "chat"
  const count = closed ? unseen.length : 0
  const toggle = () => {
    if (!closed) setPanel("chat")
    else if (count === 0) setPanel("files")
    else setPanel(ARTIFACTS_PANEL, { ...CLEARED_ARTIFACT_CHOICE, artifact: count === 1 ? unseen[0] : undefined })
  }
  return { closed, count, toggle }
}

/** `label` with how many artifacts are new, as a button that shows `NewCount` names itself. */
export function withNewCount(label: string, count: number): string {
  return count === 0 ? label : `${label}, ${count} new`
}

/** How many artifacts are new, `inline` or over the corner of the `relative` button around it. */
export function NewCount({ count, inline = false }: { count: number; inline?: boolean }) {
  if (count === 0) return null
  return (
    <span aria-hidden data-testid="new-artifacts" className={`pointer-events-none grid h-4 min-w-4 place-items-center rounded-full bg-primary px-1 text-[10px] leading-none font-medium text-primary-foreground tabular-nums ${inline ? "" : "absolute top-0.5 right-0.5"}`}>
      {count > MOST_COUNTED ? `${MOST_COUNTED}+` : count}
    </span>
  )
}
