import { useId, useRef, useState } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"
import { ShieldAlertIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { fleetSearch } from "#web/lib/layout"
import { Group } from "#web/spaces/parts"
import { useSaveNow } from "#web/spaces/saved"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { MODES, type SpacesView, type SpaceView } from "@/spaces/api"
import { commandsIn, divided, inherited, modeCap, PART_GROUPS, partOf, type Part } from "@/spaces/model"
import {
  CHANGE,
  changePart,
  HOLDS_EVERYWHERE,
  HOW_SESSIONS_START,
  MACHINE_DEFAULT,
  MODE_NAMES,
  modeCapped,
  modeSaved,
  NO_LIMIT,
  partTitle,
  partWords,
  READ_ONLY_GETS_AROUND,
  SAME_AS_ABOVE,
  SESSIONS_START_IN,
  setBy,
  SHELL_GETS_AROUND,
  spendText,
} from "@/spaces/text"
import { remoteMachines, useApp } from "@/store"

/** The choice that leaves the mode to each machine, which no mode is called. */
const UNSET = "unset"
const LINK = "inline-flex items-center underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11"
const ROW = "grid items-start gap-x-3 py-2"

/** The mode new sessions of the space start in, saved as it is chosen, and the machines that start them lower. A choice
 * made while another is being saved is saved after it. */
function StartingMode({ view, space, readOnly }: { view: SpacesView; space: SpaceView; readOnly: boolean }) {
  const id = useId()
  const { saveNow } = useSaveNow()
  const [chosen, setChosen] = useState<string | null>(null)
  const last = useRef<string | null>(null)
  const machines = remoteMachines({ nodeListing: useApp((state) => state.nodeListing) })
  const choose = async (value: string) => {
    const saving = last.current !== null
    last.current = value
    setChosen(value)
    if (saving) return
    let saved: string | null
    do {
      saved = last.current
      const mode = MODES.find((known) => known === saved) ?? null
      await saveNow({ kind: "change", id: space.id, patch: { default_mode: mode } }, modeSaved(divided(view) ? space.name : null, mode))
    } while (saved !== last.current)
    last.current = null
    setChosen(null)
  }
  return (
    <div className={cn(ROW, "gap-y-1 sm:grid-cols-[9.5rem_minmax(0,1fr)] sm:items-center")}>
      <span id={id} className="text-sm font-medium">{SESSIONS_START_IN}</span>
      {readOnly ? <span>{space.default_mode === null ? MACHINE_DEFAULT : MODE_NAMES[space.default_mode]}</span> : (
        <Select value={chosen ?? space.default_mode ?? UNSET} onValueChange={(value) => void choose(value)}>
          <SelectTrigger aria-labelledby={id} aria-busy={chosen !== null} className="min-w-44 max-sm:w-full pointer-coarse:min-h-11" data-testid="space-mode"><SelectValue /></SelectTrigger>
          <SelectContent>
            {MODES.map((mode) => <SelectItem key={mode} value={mode} className="pointer-coarse:min-h-11">{MODE_NAMES[mode]}</SelectItem>)}
            <SelectItem value={UNSET} className="pointer-coarse:min-h-11">{MACHINE_DEFAULT}</SelectItem>
          </SelectContent>
        </Select>
      )}
      {machines.map((machine) => {
        const cap = modeCap(space, machine)
        return cap !== null && (
          <Link key={machine.id} to="/nodes/$node/overview" params={{ node: machine.id }} className={cn(LINK, "text-xs text-muted-foreground sm:col-start-2")} data-testid="space-mode-capped">
            {modeCapped(machine.label, cap)}
          </Link>
        )
      })}
    </div>
  )
}

/** What the space says of `part` itself, and below it what the spaces around it say, which holds here too. Every name
 * stands there where no dialog lists them. A phone shows the value under its title, with the button beside both. */
function LimitRow({ view, space, part, edit }: { view: SpacesView; space: SpaceView; part: Part; edit: ((part: Part) => void) | null }) {
  const own = partOf(space.limits, part)
  const around = inherited(view, space.id, part)
  const most = edit === null ? Infinity : undefined
  const runs = part === "commands" ? commandsIn(view, space.id) : "none"
  const getsAround = runs === "all" ? SHELL_GETS_AROUND : runs === "read_only" && space.writes ? READ_ONLY_GETS_AROUND : null
  return (
    <li className={cn(ROW, "grid-cols-[minmax(0,1fr)_auto] sm:grid-cols-[9.5rem_minmax(0,1fr)_auto]")} data-testid="space-limit-row" data-part={part}>
      <h4 className="py-1 text-sm font-medium max-sm:pb-0">{partTitle(part)}</h4>
      <div className="flex min-w-0 flex-col items-start gap-0.5 py-1 max-sm:col-start-1 max-sm:pt-0">
        <p className={cn("wrap-anywhere", own === undefined && "text-muted-foreground")} data-testid="space-limit-value">
          {own !== undefined ? partWords(own, most) : around.length > 0 ? SAME_AS_ABOVE : NO_LIMIT}
        </p>
        {part === "budget" && own !== undefined && <p className="text-xs text-muted-foreground">{spendText(space)}</p>}
        {around.map(({ space: outer, value }) => (
          <Link key={outer.id} to={pageAddress(pageNamed("limits"), outer.id)} search={fleetSearch} className={cn(LINK, "text-xs wrap-anywhere text-muted-foreground")} data-testid="space-limit-around">
            {setBy(outer, value, most)}
          </Link>
        ))}
        {getsAround !== null && (
          <p className="flex gap-1.5 text-xs text-muted-foreground" data-testid="space-shell">
            <ShieldAlertIcon aria-hidden className="mt-px size-3.5 shrink-0" />
            {getsAround}
          </p>
        )}
      </div>
      {edit && <Button size="sm" variant="outline" className="max-sm:col-start-2 max-sm:row-span-2 max-sm:row-start-1 pointer-coarse:min-h-11" aria-label={changePart(part)} onClick={() => edit(part)} data-testid="space-limit-change">{CHANGE}</Button>}
    </li>
  )
}

/** Everything `space` limits, in groups. `edit` opens the dialog of a part, null where nothing can be changed. */
export function LimitsTab({ view, space, edit }: { view: SpacesView; space: SpaceView; edit: ((part: Part) => void) | null }) {
  return (
    <div className="flex flex-col gap-4" data-testid="space-limits">
      {space.parent === null ? divided(view) && <p className="text-muted-foreground">{HOLDS_EVERYWHERE}</p> : (
        <Group title={HOW_SESSIONS_START}><StartingMode view={view} space={space} readOnly={edit === null} /></Group>
      )}
      {PART_GROUPS.map(({ title, parts }) => (
        <Group key={title} title={title}>
          <ul className="flex flex-col divide-y">
            {parts.map((part) => <LimitRow key={part} view={view} space={space} part={part} edit={edit} />)}
          </ul>
        </Group>
      ))}
    </div>
  )
}
