import { worktreeKey, type WorktreeRef } from "@/center/model"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { useApp } from "@/store"
import { intelStatus, problems } from "./problems"
import { useFileInfo } from "./file-info"
import { InfoIcon } from "lucide-react"

export default function IntelStatus({ worktree, path }: { worktree: WorktreeRef; path: string }) {
  const info = useFileInfo(worktreeKey(worktree), path)
  const state = useApp(state => state.intel[worktreeKey(worktree)])
  const preferences = useApp(state => state.intelPreferences)
  const setPreferences = useApp(state => state.setIntelPreferences)
  const panel = useApp(state => state.intelPanel)
  const setPanel = useApp(state => state.setIntelPanel)
  const hostLabel = intelStatus(state, preferences.enabled)
  const label = hostLabel === "Ready" && info?.supported === false ? "Unsupported" : hostLabel === "Ready" && info?.indexed === false ? "Not indexed yet" : hostLabel
  const coverage = state?.status?.coverage
  return <>
    <button className="wb-action text-xs" aria-label={`Problems, ${problems(state).length}, ${label}`} title="Toggle Problems (Ctrl/Cmd+Shift+M)" onClick={() => setPanel(panel?.kind === "problems" && worktreeKey(panel.worktree) === worktreeKey(worktree) ? null : { kind: "problems", worktree })}>{label}</button>
    <Popover>
      <PopoverTrigger asChild><button className="wb-action text-xs" aria-label="Code intelligence details"><InfoIcon className="size-4" /></button></PopoverTrigger>
      <PopoverContent aria-label="Code intelligence coverage">
        <strong>{label}</strong>
        <p>Syntax checks and approximate, name-based navigation. No type checking.</p>
        {coverage && <p>{coverage.indexed} indexed · {coverage.skipped} skipped · {coverage.truncated} truncated</p>}
        <p>{state?.status?.complete ? "Index coverage complete" : "Index coverage incomplete"} · {state?.status?.watching ? "Watching disk changes" : "Disk changes may be stale"}</p>
        {state?.error && <p role="status">{state.error}</p>}
        <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={preferences.enabled} onChange={event => setPreferences({ enabled: event.target.checked })} />Code intelligence</label>
        <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={preferences.automaticCompletion} onChange={event => setPreferences({ automaticCompletion: event.target.checked })} />Automatic completion</label>
      </PopoverContent>
    </Popover>
  </>
}
