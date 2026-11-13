import type { ReactNode } from "react"

import {
  DropdownMenu, DropdownMenuCheckboxItem, DropdownMenuContent, DropdownMenuLabel, DropdownMenuRadioGroup, DropdownMenuRadioItem,
  DropdownMenuSeparator, DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type { GitRefs, GraphSource } from "../../schema"
import { splitRemoteBranch } from "./format"

const REF = "ref:"
const SOURCES = [
  ["auto", "Auto"],
  ["local", "Local Branches"],
  ["tracked", "Local + Upstreams"],
  ["all", "All Branches"],
] as const
const LOCAL_GROUP = "Local"

function sourceValue(source: GraphSource): string {
  return source.source === "ref" ? `${REF}${source.ref}` : source.source
}

export function sourceLabel(source: GraphSource): string {
  return source.source === "ref" ? source.ref : SOURCES.find(([value]) => value === source.source)![1]
}

/** The branches, then each remote's branches, under its name. */
function branchGroups(refs: GitRefs): [string, string[]][] {
  const remotes = new Map<string, string[]>(refs.remote_names.map(remote => [remote, []]))
  for (const { name } of refs.remotes) {
    const remote = splitRemoteBranch(name, refs.remote_names)?.[0]
    if (remote) remotes.get(remote)!.push(name)
  }
  return [[LOCAL_GROUP, refs.branches.map(branch => branch.name)], ...remotes]
}

/** Picks the history a graph shows: HEAD and its upstream, the branches,
 * those and their upstreams, every branch but those of hidden remotes, or
 * one ref. `extra` items follow. */
export function SourceMenu({ source, setSource, refs, extra, children }: { source: GraphSource; setSource: (source: GraphSource) => void; refs: GitRefs | null; extra?: ReactNode; children: ReactNode }) {
  const value = sourceValue(source)
  const choose = (next: string) => {
    const kind = SOURCES.find(([known]) => known === next)?.[0]
    setSource(kind ? { source: kind } : { source: "ref", ref: next.slice(REF.length) })
  }
  const hidden = source.source === "all" ? source.hide_remotes ?? [] : []
  const toggleRemote = (remote: string) => setSource({
    source: "all", hide_remotes: hidden.includes(remote) ? hidden.filter(name => name !== remote) : [...hidden, remote],
  })
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>{children}</DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-56">
      <DropdownMenuRadioGroup value={value} onValueChange={choose}>
        {SOURCES.map(([kind, label]) => <DropdownMenuRadioItem key={kind} value={kind}>{label}</DropdownMenuRadioItem>)}
      </DropdownMenuRadioGroup>
      <DropdownMenuSub>
        <DropdownMenuSubTrigger disabled={source.source !== "all" || !refs?.remote_names.length}>Remotes</DropdownMenuSubTrigger>
        <DropdownMenuSubContent className="max-h-80 max-w-72 overflow-auto">
          {refs?.remote_names.map(remote => <DropdownMenuCheckboxItem key={remote} checked={!hidden.includes(remote)} onSelect={event => event.preventDefault()}
            onCheckedChange={() => toggleRemote(remote)}><span className="truncate">{remote}</span></DropdownMenuCheckboxItem>)}
        </DropdownMenuSubContent>
      </DropdownMenuSub>
      <DropdownMenuSeparator />
      <DropdownMenuSub>
        <DropdownMenuSubTrigger disabled={!refs}>Branch</DropdownMenuSubTrigger>
        <DropdownMenuSubContent className="max-h-80 max-w-72 overflow-auto">
          <DropdownMenuRadioGroup value={value} onValueChange={choose}>
            {refs && branchGroups(refs).filter(([, names]) => names.length > 0).map(([group, names]) => <div key={group} role="group" aria-label={group}>
              <DropdownMenuLabel className="text-xs text-muted-foreground">{group}</DropdownMenuLabel>
              {names.map(name => <DropdownMenuRadioItem key={name} value={`${REF}${name}`}><span className="truncate">{name}</span></DropdownMenuRadioItem>)}
            </div>)}
          </DropdownMenuRadioGroup>
        </DropdownMenuSubContent>
      </DropdownMenuSub>
      {extra && <><DropdownMenuSeparator />{extra}</>}
    </DropdownMenuContent>
  </DropdownMenu>
}
