import { useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { BlockedEditor } from "#web/spaces/blocked-editor"
import { ChoiceCards } from "#web/spaces/parts"
import type { SpaceView } from "@/spaces/api"
import { patternsLost, type Commands } from "@/spaces/model"
import {
  ALL_COMMANDS,
  ALL_COMMANDS_DETAIL,
  alsoBlocked,
  NO_COMMANDS,
  NO_COMMANDS_DETAIL,
  partTitle,
  READ_ONLY_COMMANDS,
  READ_ONLY_GETS_AROUND,
  readOnlyDetail,
  removesPattern,
  stillNoCommands,
} from "@/spaces/text"

/** Which commands agents may run on this machine: all but those blocked one by one, the ones that only read, or none. What
 * is blocked one by one stays blocked with every choice. */
export function CommandsEditor({ space, several, tools, value = { runs: "all", blocked: [] }, onChange, unset, around, problem }: {
  space: SpaceView
  /** Whether there is a space besides General. */
  several: boolean
  /** The tools whose calls can be blocked one by one. */
  tools: string[]
  /** What the editor starts from, undefined for a space that sets nothing itself. */
  value: Commands | undefined
  /** `unfinished` while the field holds a command that is not added, so no save drops it. */
  onChange: (value: Commands | undefined, unfinished: boolean) => void
  /** What setting nothing means where a space around says something. */
  unset: { label: string; detail?: string }
  /** What the spaces around this one say, which holds here whatever is chosen. */
  around: { space: SpaceView; value: Commands }[]
  problem: string | null
}) {
  const [{ runs, blocked }, setValue] = useState(value)
  const change = (next: Partial<Commands>, unfinished = false) => {
    const now = { runs, blocked, ...next }
    setValue(now)
    onChange(now.runs === "all" && now.blocked.length === 0 ? undefined : now, unfinished)
  }
  const blocking = around.find((outer) => outer.value.runs === "none")?.space.name
  const lost = patternsLost(space.limits, runs)
  return (
    <div className="flex flex-col gap-3" data-testid="commands-editor">
      <ChoiceCards
        label={partTitle("commands")}
        value={runs}
        choices={{
          all: around.length > 0 ? unset : { label: ALL_COMMANDS, detail: ALL_COMMANDS_DETAIL },
          read_only: { label: READ_ONLY_COMMANDS, detail: readOnlyDetail(several) },
          none: { label: NO_COMMANDS, detail: NO_COMMANDS_DETAIL },
        }}
        onChange={(runs) => change({ runs })}
        testId="commands"
      />
      {lost.length > 0 && <Notice tone="warning" data-testid="commands-lost">{lost.map((entry) => <p key={entry}>{removesPattern(entry, runs === "none")}</p>)}</Notice>}
      {runs === "read_only" && blocking !== undefined && <p className="text-xs text-muted-foreground" data-testid="commands-still-none">{stillNoCommands(blocking)}</p>}
      {runs === "read_only" && blocking === undefined && space.writes && <Notice tone="warning" data-testid="commands-warning">{READ_ONLY_GETS_AROUND}</Notice>}
      {runs === "read_only" && blocked.length > 0 && <p className="text-xs text-muted-foreground" data-testid="commands-also-blocked">{alsoBlocked(blocked)}</p>}
      {runs !== "all" && problem !== null && <p role="alert" className="text-xs text-destructive">{problem}</p>}
      {runs === "all" && (
        <BlockedEditor
          space={space.id}
          tools={tools}
          value={blocked}
          onChange={(blocked, unfinished) => change({ blocked }, unfinished)}
          above={around.map((outer) => ({ space: outer.space.name, calls: outer.value.blocked }))}
          problem={problem}
        />
      )}
    </div>
  )
}
