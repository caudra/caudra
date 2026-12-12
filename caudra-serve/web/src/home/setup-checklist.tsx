import { CheckIcon } from "lucide-react"
import { useState } from "react"

import { Button } from "#web/components/ui/button"
import { HubLoginDialog } from "#web/hub-provider-accounts/login-dialog"
import { toggleSetting } from "#web/lib/toggle-setting"
import { AddProjectPicker } from "#web/projects/add-project-picker"
import { SELF_NODE } from "@/lib/node"
import { setupChecklist } from "@/setup/checklist"
import { everyProject, useApp } from "@/store"

const useHidden = toggleSetting("caudra-hide-setup", { on: "true", off: "false", fallback: false })

export function SetupChecklist({ focusStarter }: { focusStarter: () => void }) {
  const [hidden, hide] = useHidden()
  const [adding, setAdding] = useState(false)
  const model = useApp(state => state.modelSetup)
  const hasProject = useApp(state => everyProject(state).length > 0)
  const hasSession = useApp(state => !!(state.listed?.length || Object.keys(state.known).length || Object.keys(state.sessions).length ||
    everyProject(state).some(project => project.sessions.length || project.worktrees?.some(tree => tree.sessions.length))))
  const steps = setupChecklist(hasProject, model, hasSession, hidden)
  if (!steps) return null
  return (
    <section aria-label="Getting started" className="min-w-0 rounded-xl border bg-card px-4 py-3 text-card-foreground" data-testid="setup-checklist">
      <header className="flex items-center justify-between gap-2">
        <h2 className="font-medium">Getting started</h2>
        <Button size="sm" variant="ghost" className="text-muted-foreground pointer-coarse:min-h-11" onClick={() => hide(true)}>Hide</Button>
      </header>
      <ol className="mt-2 grid gap-1 sm:grid-cols-3">
        {steps.map(({ key, label, done }, index) => {
          const button = <Button type="button" variant="ghost" size="sm" className="h-auto min-h-9 min-w-0 shrink justify-start whitespace-normal text-left pointer-coarse:min-h-11"
            onClick={key === "project" ? () => setAdding(true) : key === "session" ? focusStarter : undefined}>{label}</Button>
          return (
            <li key={key} className="flex min-w-0 items-center gap-1.5">
              <span className="grid size-6 shrink-0 place-items-center rounded-full bg-muted text-xs font-medium text-muted-foreground">
                {done ? <><CheckIcon aria-hidden className="size-3.5" /><span className="sr-only">Done:</span></> : index + 1}
              </span>
              {done ? <span className="min-w-0 px-2.5 py-1 text-sm text-muted-foreground">{label}
                {key === "provider" && <span className="block break-all text-xs">{model?.model}</span>}
              </span> : key === "provider" ? <HubLoginDialog trigger={button} /> : button}
            </li>
          )
        })}
      </ol>
      {adding && <AddProjectPicker node={SELF_NODE} close={() => setAdding(false)} />}
    </section>
  )
}
