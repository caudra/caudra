import { GitBranchIcon, NetworkIcon } from "lucide-react"
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react"

import { Sticky, StickyScope, StickyStack } from "#web/components/surfaces/sticky"
import {
  DropdownMenu, DropdownMenuCheckboxItem, DropdownMenuContent, DropdownMenuLabel, DropdownMenuRadioGroup, DropdownMenuRadioItem,
  DropdownMenuSeparator, DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import type { GitRefs, GraphSource } from "@/workbench/schema"
import { splitRemoteBranch } from "./format"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"

const REF = "ref:"
const SOURCES = [
  ["auto", "Auto"],
  ["local", "Local Branches"],
  ["tracked", "Local + Upstreams"],
  ["all", "All Branches"],
] as const
const LOCAL_GROUP = "Local"
export const BRANCH_FILTER = "Filter branches"
export const NO_BRANCH_MATCHES = "No matching branches"
const MATCH = '[role="menuitemradio"]'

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

/** Whether a key types a character, which goes to the filter rather than
 * jumping to the item it starts. */
const types = (event: KeyboardEvent) => event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey

/** The branches to show one of, under a filter that has the focus whenever
 * no branch does. Enter picks the first match, and ArrowDown moves to it. */
function BranchMenu({ refs, value, choose }: { refs: GitRefs | null; value: string; choose: (next: string) => void }) {
  const [query, setQuery] = useState("")
  const input = useRef<HTMLInputElement>(null)
  const needle = query.trim().toLowerCase()
  const groups = refs ? branchGroups(refs).map(([group, names]) => [group, names.filter(name => name.toLowerCase().includes(needle))] as const).filter(([, names]) => names.length > 0) : []
  const first = () => input.current?.closest("[data-radix-menu-content]")?.querySelector<HTMLElement>(MATCH)
  const onFilterKey = (event: KeyboardEvent) => {
    if (event.key === "Escape") return
    event.stopPropagation()
    if (event.key === "ArrowDown") { event.preventDefault(); first()?.focus() }
    if (event.key === "Enter") { event.preventDefault(); first()?.click() }
  }
  return <DropdownMenuSub onOpenChange={open => { if (!open) setQuery("") }}>
    <DropdownMenuSubTrigger disabled={!refs}><GitBranchIcon />Branch</DropdownMenuSubTrigger>
    <DropdownMenuSubContent className="max-h-80 w-64 overflow-auto pt-0 [--sticky-surface:var(--popover)]"
      onFocus={event => { if (event.target === event.currentTarget) moveKeyboardTo(input.current) }}
      onKeyDown={event => {
        if (event.target === input.current || !types(event)) return
        event.preventDefault()
        setQuery(previous => previous + event.key)
        input.current?.focus()
      }}>
      <StickyScope>
        <StickyStack className="z-20 -mx-1 p-1" header={<>
          <FocusOnMount input={input} />
          <input ref={input} value={query} onChange={event => setQuery(event.target.value)} onKeyDown={onFilterKey} placeholder={BRANCH_FILTER} aria-label={BRANCH_FILTER}
            className="h-7 w-full rounded-md border bg-transparent px-2 text-sm outline-none placeholder:text-muted-foreground focus-visible:ring-1 focus-visible:ring-ring" />
        </>}>
          {groups.length === 0 && <div className="px-2 py-1.5 text-sm text-muted-foreground">{NO_BRANCH_MATCHES}</div>}
          <DropdownMenuRadioGroup value={value} onValueChange={choose}>
            {groups.map(([group, names]) => <div key={group} role="group" aria-label={group}>
              <Sticky className="-mx-1 px-1"><DropdownMenuLabel className="text-xs text-muted-foreground">{group}</DropdownMenuLabel></Sticky>
              {names.map(name => <DropdownMenuRadioItem key={name} value={`${REF}${name}`}><span className="truncate">{name}</span></DropdownMenuRadioItem>)}
            </div>)}
          </DropdownMenuRadioGroup>
        </StickyStack>
      </StickyScope>
    </DropdownMenuSubContent>
  </DropdownMenuSub>
}

/** Focuses the filter as the submenu opens, which Radix leaves to the trigger
 * when a pointer opened it. */
function FocusOnMount({ input }: { input: RefObject<HTMLInputElement | null> }) {
  useEffect(() => { moveKeyboardTo(input.current, { preventScroll: true }) }, [input])
  return null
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
        {SOURCES.map(([kind, label]) => <DropdownMenuRadioItem key={kind} inset value={kind}>{label}</DropdownMenuRadioItem>)}
      </DropdownMenuRadioGroup>
      <DropdownMenuSub>
        <DropdownMenuSubTrigger disabled={source.source !== "all" || !refs?.remote_names.length}><NetworkIcon />Remotes</DropdownMenuSubTrigger>
        <DropdownMenuSubContent className="max-h-80 max-w-72 overflow-auto">
          {refs?.remote_names.map(remote => <DropdownMenuCheckboxItem key={remote} checked={!hidden.includes(remote)} onSelect={event => event.preventDefault()}
            onCheckedChange={() => toggleRemote(remote)}><span className="truncate">{remote}</span></DropdownMenuCheckboxItem>)}
        </DropdownMenuSubContent>
      </DropdownMenuSub>
      <DropdownMenuSeparator />
      <BranchMenu refs={refs} value={value} choose={choose} />
      {extra && <><DropdownMenuSeparator />{extra}</>}
    </DropdownMenuContent>
  </DropdownMenu>
}
