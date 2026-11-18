import { worktreeKey, type WorktreeRef } from "@/center/model"
import { Popover, PopoverBody, PopoverContent, PopoverFooter, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import { useApp } from "@/store"
import { intelStatus, problems } from "./problems"
import { useFileInfo } from "./file-info"
import { InfoIcon } from "lucide-react"

export default function IntelStatus({ worktree, path }: { worktree: WorktreeRef; path: string }) {
  const info = useFileInfo(worktreeKey(worktree), path)
  const key = worktreeKey(worktree)
  const count = useApp(state => problems(state.intel[key]).length)
  const status = useApp(state => state.intel[key]?.status)
  const error = useApp(state => state.intel[key]?.error)
  const unavailable = useApp(state => Object.hasOwn(state.intel[key]?.unavailable ?? {}, path) ? state.intel[key].unavailable[path] : undefined)
  const preferences = useApp(state => state.intelPreferences)
  const setPreferences = useApp(state => state.setIntelPreferences)
  const panel = useApp(state => state.intelPanel)
  const setPanel = useApp(state => state.setIntelPanel)
  const hostLabel = useApp(state => intelStatus(state.intel[key], state.intelPreferences.enabled))
  const label = hostLabel === "Ready" && info?.supported === false ? "Unsupported" : hostLabel === "Ready" && unavailable ? "Unavailable" : hostLabel === "Ready" && info?.indexed === false ? "Not indexed yet" : hostLabel
  const coverage = status?.coverage
  return <>
    <button className="wb-action text-xs" aria-label={`Problems, ${count}, ${label}`} title="Toggle Problems (Ctrl/Cmd+Shift+M)" onClick={() => setPanel(panel?.kind === "problems" && worktreeKey(panel.worktree) === worktreeKey(worktree) ? null : { kind: "problems", worktree })}>{label}</button>
    <Popover>
      <PopoverTrigger asChild><button className="wb-action text-xs" aria-label="Code intelligence details"><InfoIcon className="size-4" /></button></PopoverTrigger>
      <PopoverContent aria-label="Code intelligence coverage" showCloseButton>
        <PopoverHeader><PopoverTitle>{label}</PopoverTitle></PopoverHeader>
        <PopoverBody className="space-y-2.5">
          <p>Syntax checks and approximate, name-based navigation. No type checking.</p>
          {coverage && <p>{coverage.indexed} indexed · {coverage.skipped} skipped · {coverage.truncated} truncated</p>}
          <p>{status?.complete ? "Index coverage complete" : "Index coverage incomplete"} · {status?.watching ? "Watching disk changes" : "Not watching disk changes"}</p>
          {(unavailable || error) && <p role="status">{unavailable || error}</p>}
        </PopoverBody>
        <PopoverFooter>
          <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={preferences.enabled} onChange={event => setPreferences({ enabled: event.target.checked })} />Code intelligence</label>
          <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={preferences.automaticCompletion} onChange={event => setPreferences({ automaticCompletion: event.target.checked })} />Automatic completion</label>
        </PopoverFooter>
      </PopoverContent>
    </Popover>
  </>
}
