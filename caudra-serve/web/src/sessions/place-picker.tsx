import { useRef, useState } from "react"
import { CheckIcon, FolderIcon, FolderSearchIcon, GitBranchIcon, SearchIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { Sticky, StickyScope } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetContent, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { MachineMark } from "#web/nodes/machine-mark"
import { AddProjectPicker } from "#web/projects/add-project-picker"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { checkouts, type Project } from "@/projects/api"
import { placeOptions, type SessionPlace } from "@/sessions/place"
import { GENERAL } from "@/spaces/api"
import { projectInPickedSpace } from "@/spaces/scope"
import { placeText } from "#web/spaces/switch"
import { hubName, newSessionRefusal, remoteMachines, useApp } from "@/store"

export default function PlacePicker({ place, pinned, pick, close, focus, existingOnly }: {
  place?: SessionPlace | null
  pinned?: Project
  pick: (place: SessionPlace) => void
  close?: () => void
  focus?: boolean
  existingOnly?: boolean
}) {
  const remotes = useApp(useShallow(remoteMachines))
  const hub = useApp(hubName)
  const local = useApp(state => state.projectTree)
  const linked = useApp(state => state.nodeProjects)
  const picked = useApp(useShallow(({ space, spaces }) => ({ space, spaces })))
  const [query, setQuery] = useState("")
  const [browsing, setBrowsing] = useState<NodeId | null>(null)
  const search = useRef<HTMLInputElement>(null)
  const phone = usePhoneLayout()
  const filter = query.trim().toLowerCase()
  const machines = [undefined, ...remotes].flatMap(machine => {
    const node = machine?.id ?? SELF_NODE
    if (pinned && node !== place?.node) return []
    const label = machine?.label ?? hub
    const refusal = machine && newSessionRefusal(machine)
    const { projects, roots } = placeOptions(machine, machine ? linked[node] ?? null : local)
    const listed = pinned ? [pinned] : projects ?? []
    const inPicked = listed.filter(project => projectInPickedSpace(picked, project))
    const rows = [
      ...checkouts([...inPicked, ...listed.filter(project => !inPicked.includes(project))])
        .map(({ label, group, project }) => ({ label, cwd: group.root, git: project.worktrees !== null, space: (project.spaces ?? [GENERAL]).flatMap(id => placeText(picked.spaces, id) ?? []).join(", ") })),
      ...(pinned ? [] : roots.map(cwd => ({ label: cwd, cwd, git: false, space: "" }))),
    ].filter(row => `${label} ${row.label} ${row.cwd} ${row.space}`.toLowerCase().includes(filter))
    return [{ node, label, rows, refusal }]
  })
  const body = (
    <div data-slot="place-picker" data-testid="place-picker" className="min-w-0 overflow-hidden rounded-xl border bg-popover text-popover-foreground shadow-sm"
      onKeyDown={event => {
        if (event.nativeEvent.isComposing || browsing) return
        if (event.key === "Escape") {
          event.stopPropagation()
          close?.()
          return
        }
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp" && !(event.key === "Enter" && event.target === search.current)) return
        event.preventDefault()
        const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"))
        const index = buttons.findIndex(button => button === event.target)
        if (event.key === "Enter") buttons.find(button => button.dataset.cwd)?.click()
        else if (event.key === "ArrowUp" && index <= 0) search.current?.focus()
        else buttons[index + (event.key === "ArrowDown" ? 1 : -1)]?.focus()
      }}>
      {!existingOnly && browsing && <AddProjectPicker node={browsing} keepLayout close={() => setBrowsing(null)} selected={cwd => pick({ node: browsing, cwd })} />}
      <div className="flex items-center gap-2 border-b px-3">
        <SearchIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <Input ref={search} autoFocus={focus && !phone} type="search" value={query} onChange={event => setQuery(event.target.value)}
          aria-label="Search places" placeholder="Search projects, branches and folders" autoComplete="off" spellCheck={false}
          className="h-11 border-0 px-0 shadow-none focus-visible:ring-0 dark:bg-transparent" />
      </div>
      <div className="max-h-[min(20rem,36dvh)] overflow-auto overscroll-contain p-1 [--sticky-inset:-0.25rem] [--sticky-surface:var(--popover)]">
        <StickyScope>
          {machines.every(machine => !machine.rows.length) && <p role="status" className="px-3 py-2 text-sm text-muted-foreground">{query.trim() ? "No matching places." : "Choose a folder to start in."}</p>}
          {machines.map(({ node, label, rows, refusal }) => (
            <section aria-label={label} key={node} data-node={node} className="not-first:border-t">
              {remotes.length > 0 && <Sticky className="-mx-1 flex flex-wrap items-center gap-x-2 gap-y-1 px-4 py-2 text-xs font-medium text-muted-foreground">
                <span className="flex max-w-full items-center gap-2"><MachineMark node={node} /> <span className="truncate">{label}</span></span>{refusal && <span>{refusal}</span>}
              </Sticky>}
              {rows.map(({ label, cwd, git, space }) => {
                const selected = node === place?.node && cwd === place.cwd
                const Icon = git ? GitBranchIcon : FolderIcon
                return <Button key={cwd} type="button" variant="ghost" data-cwd={cwd} aria-current={selected} title={cwd} disabled={!!refusal}
                  className="h-auto min-h-11 w-full justify-start gap-2 px-3 py-2 text-left aria-current:bg-muted" onClick={() => pick({ node, cwd })}>
                  <Icon aria-hidden className="text-muted-foreground" />
                  <span className="min-w-0 flex-1 truncate">{label}{cwd !== label && <span className="block truncate text-xs font-normal text-muted-foreground">{cwd}</span>}</span>
                  {space && <span className="shrink-0 text-xs font-normal text-muted-foreground" data-testid="place-space">{space}</span>}
                  {selected && <CheckIcon aria-hidden />}
                </Button>
              })}
              {!existingOnly && !pinned && !refusal && <Button type="button" variant="ghost" className="min-h-11 w-full justify-start gap-2 px-3" onClick={() => setBrowsing(node)}>
                <FolderSearchIcon aria-hidden />Browse folders…
              </Button>}
            </section>
          ))}
        </StickyScope>
      </div>
    </div>
  )
  if (!phone || !focus) return body
  return <Sheet open onOpenChange={open => { if (!open) close?.() }}>
    <SheetContent side="bottom" aria-describedby={undefined} className="max-h-[85dvh] gap-2 px-3 pb-[max(1rem,env(safe-area-inset-bottom))]">
      <SheetHeader className="pb-0"><SheetTitle>Choose a place</SheetTitle></SheetHeader>
      {body}
    </SheetContent>
  </Sheet>
}
