import { CheckIcon, ChevronDownIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { Textarea } from "@/components/ui/textarea"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"

const MAC = /Mac|iPhone|iPad/.test(globalThis.navigator?.platform ?? "")

export type CommitMode = "commit" | "amend" | "push"

type CommitBoxProps = {
  message: string
  setMessage: (message: string) => void
  branch: string | null
  /** Why Commit can't run, or null when it can. */
  blocked: string | null
  amendBlocked: string | null
  undoBlocked: string | null
  commit: (mode: CommitMode) => void
  undo: () => void
}

/** The commit message and a split Commit button whose menu amends, pushes after, or undoes the last commit. */
export function CommitBox({ message, setMessage, branch, blocked, amendBlocked, undoBlocked, commit, undo }: CommitBoxProps) {
  const shortcut = MAC ? "⌘Enter" : "Ctrl+Enter"
  return <form className="flex flex-col gap-1.5 px-2 pb-2" onSubmit={event => { event.preventDefault(); if (!blocked) commit("commit") }}>
    <Textarea aria-label="Commit message" placeholder={`Message (${shortcut} to commit${branch ? ` on "${branch}"` : ""})`} value={message} rows={1}
      className="max-h-40 min-h-8 resize-none rounded-sm px-2 py-1 text-[13px] md:text-[13px]" onChange={event => setMessage(event.target.value)}
      onKeyDown={event => { if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); event.currentTarget.form?.requestSubmit() } }} />
    <div className="flex">
      <Tooltip>
        <TooltipTrigger asChild>
          <span className="flex min-w-0 flex-1" tabIndex={blocked ? 0 : undefined}>
            <Button type="submit" size="sm" className="min-w-0 flex-1 rounded-sm rounded-r-none" disabled={!!blocked}><CheckIcon />Commit</Button>
          </span>
        </TooltipTrigger>
        <TooltipContent>{blocked ?? `Commit the staged changes${branch ? ` on "${branch}"` : ""}`}</TooltipContent>
      </Tooltip>
      <DropdownMenu>
        <DropdownMenuTrigger asChild><Button type="button" size="icon-sm" className="rounded-sm rounded-l-none border-l border-l-primary-foreground/20" aria-label="More commit actions"><ChevronDownIcon /></Button></DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-52">
          <DropdownMenuItem disabled={!!blocked} onSelect={() => commit("commit")}>Commit</DropdownMenuItem>
          <DropdownMenuItem disabled={!!amendBlocked} onSelect={() => commit("amend")}>Commit (Amend)</DropdownMenuItem>
          <DropdownMenuItem disabled={!!blocked} onSelect={() => commit("push")}>Commit & Push</DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem disabled={!!undoBlocked} onSelect={undo}>Undo Last Commit…</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  </form>
}
