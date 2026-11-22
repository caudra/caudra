import { CheckIcon, ChevronDownIcon, CloudUploadIcon, GitCommitVerticalIcon, PencilIcon, Undo2Icon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Textarea } from "#web/components/ui/textarea"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { commitLabel, type CommitMode } from "./model"

const MAC = /Mac|iPhone|iPad/.test(globalThis.navigator?.platform ?? "")
const MENU: CommitMode[] = [{}, { all: true }, { amend: true }, { amend: true, all: true }]

type CommitBoxProps = {
  message: string
  setMessage: (message: string) => void
  branch: string | null
  /** What the Commit button does. */
  primary: CommitMode
  /** Why committing as a mode can't run, or null when it can. */
  blocker: (mode: CommitMode) => string | null
  undoBlocked: string | null
  commit: (mode: CommitMode) => void
  undo: () => void
}

/** The commit message and a split Commit button whose menu commits the
 * staged or every tracked change, amends, pushes after, or undoes the last commit. */
export function CommitBox({ message, setMessage, branch, primary, blocker, undoBlocked, commit, undo }: CommitBoxProps) {
  const shortcut = MAC ? "⌘Enter" : "Ctrl+Enter"
  const blocked = blocker(primary)
  const on = branch ? ` on "${branch}"` : ""
  const item = (mode: CommitMode) => <DropdownMenuItem key={commitLabel(mode)} disabled={!!blocker(mode)} onSelect={() => commit(mode)}>
    {mode.push ? <CloudUploadIcon /> : mode.amend ? <PencilIcon /> : <GitCommitVerticalIcon />}
    {commitLabel(mode)}
  </DropdownMenuItem>
  return <form className="flex flex-col gap-1.5 px-2 pb-2" onSubmit={event => { event.preventDefault(); if (!blocked) commit(primary) }}>
    <Textarea aria-label="Commit message" placeholder={`Message (${shortcut} to commit${on})`} value={message} rows={1}
      className="max-h-40 min-h-8 resize-none rounded-sm px-2 py-1 text-[13px] md:text-[13px]" onChange={event => setMessage(event.target.value)}
      onKeyDown={event => { if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); event.currentTarget.form?.requestSubmit() } }} />
    <div className="flex">
      <Tooltip>
        <TooltipTrigger asChild>
          <span className="flex min-w-0 flex-1" tabIndex={blocked ? 0 : undefined}>
            <Button type="submit" size="sm" className="min-w-0 flex-1 rounded-sm rounded-r-none" disabled={!!blocked}><CheckIcon />{commitLabel(primary)}</Button>
          </span>
        </TooltipTrigger>
        <TooltipContent>{blocked ?? (primary.all ? `Commit every tracked change${on}, leaving untracked files out` : `Commit the staged changes${on}`)}</TooltipContent>
      </Tooltip>
      <DropdownMenu>
        <DropdownMenuTrigger asChild><Button type="button" size="icon-sm" className="rounded-sm rounded-l-none border-l border-l-primary-foreground/20" aria-label="More commit actions"><ChevronDownIcon /></Button></DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-56">
          {MENU.map(item)}
          {item({ ...primary, push: true })}
          <DropdownMenuSeparator />
          <DropdownMenuItem disabled={!!undoBlocked} onSelect={undo}><Undo2Icon />Undo Last Commit…</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  </form>
}
