import { useId, useState } from "react"
import { XIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { patternWords, reachesOf, sayCommand } from "#web/spaces/command-entry"
import { useActivity, useLists } from "#web/spaces/entries"
import { EntryField, type Said } from "#web/spaces/entry-field"
import type { SpaceId } from "@/spaces/api"
import { SHELL } from "@/spaces/model"
import type { BlockedCall } from "@/spaces/refusal"
import { TOOL } from "@/spaces/text"

const BLOCKED = "Blocked so far"
const NOTHING_BLOCKED_HERE = "Nothing is blocked here yet."
const COMMAND = "Command"
const COMMAND_EXAMPLE = "git push *"
const CALL_EXAMPLE = "src/**"
const URL_SCHEME = /^[a-z][a-z\d+.-]*:\/\//i
const NOTHING_RAN = "No command ran here yet. Type one."
const ONLY_COMMANDS_LISTED = "Only shell commands are listed here."
const HOW_MUCH = "How much to block"
/** What each reach is called before there is a command to name it by. */
const REACHES = ["Only this command", "Every command that starts like it", "Every command of that program"]
const TARGET = "pointer-coarse:min-h-11"

/** What the field says of a call of any tool but the shell, whose patterns are a path or a text. */
function sayCall(tool: string, text: string, names: string[]): { said: Said; name: string | null } {
  const pattern = text.trim()
  if (pattern === "") return { said: { text: `Write what ${tool} must not be called with. ${CALL_EXAMPLE} stands for every file in src.` }, name: null }
  if (pattern.endsWith("/*") && !URL_SCHEME.test(pattern)) {
    const subtree = `${pattern}*`
    return { said: { text: "This pattern matches no files. Use /** to include everything in the folder.", wrong: true, fixes: [{ label: `Use ${subtree}`, take: subtree }] }, name: null }
  }
  if (names.includes(pattern)) return { said: { text: "This is blocked here already." }, name: null }
  return { said: { text: `Blocks ${tool} with ${pattern}. Not added yet.` }, name: pattern }
}

/** The commands a space blocks. A command from the list only fills the field, and what the field holds is added first and
 * saved after that. */
export function BlockedEditor({ space, tools, value = [], onChange, above, problem }: {
  space: SpaceId
  tools: string[]
  value: BlockedCall[] | undefined
  /** `unfinished` while the field holds a text that is not added, so no save drops it. */
  onChange: (value: BlockedCall[] | undefined, unfinished: boolean) => void
  /** What the spaces around this one block. */
  above: { space: string; calls: BlockedCall[] }[]
  problem: string | null
}) {
  const id = useId()
  const { lists, status } = useLists("blocked", useActivity(space))
  const [calls, setCalls] = useState(value)
  const [tool, setTool] = useState(SHELL)
  const [text, setText] = useState("")
  /** What the ways to block it are made from, which stays when one of them fills the field. */
  const [from, setFrom] = useState("")
  const [picked, setPicked] = useState<string | null>(null)
  const shell = tool === SHELL
  const scopes = (of: BlockedCall[]) => of.filter((call) => call.tool === tool).map(({ scope }) => scope)
  const { said, name } = shell ? sayCommand(text, { names: scopes(calls), above: above.map((level) => ({ space: level.space, names: scopes(level.calls) })), picked }) : sayCall(tool, text, scopes(calls))
  const [exact, start, program] = reachesOf(from)
  const change = (next: { calls?: BlockedCall[]; text?: string; from?: string }) => {
    const now = { calls, text, ...next }
    setCalls(now.calls)
    setText(now.text)
    if (next.from !== undefined) setFrom(next.from)
    const left = now.text.trim()
    onChange(now.calls.length > 0 ? now.calls : undefined, left !== "" && !now.calls.some((call) => call.tool === tool && call.scope === left))
  }
  return (
    <div className="flex flex-col gap-4">
      <section aria-labelledby={`${id}-list`} className="flex flex-col gap-1">
        <h3 id={`${id}-list`} className="text-sm font-medium">{BLOCKED}</h3>
        <ul className="flex flex-col divide-y rounded-lg border">
          {calls.map((call, index) => (
            <li key={`${call.tool} ${call.scope}`} className="flex min-h-9 items-center gap-2 py-0.5 pr-0.5 pl-2.5" data-testid="blocked-row">
              <span className="min-w-0 flex-1 font-mono text-xs break-all" data-testid="blocked-pattern">{call.tool === SHELL ? call.scope : `${call.tool} ${call.scope}`}</span>
              {call.tool === SHELL && <span className="max-w-1/2 shrink-0 text-xs wrap-anywhere text-muted-foreground max-sm:hidden">{patternWords(call.scope)}</span>}
              <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={`Stop blocking ${call.scope}`} title={`Stop blocking ${call.scope}`} onClick={() => change({ calls: calls.toSpliced(index, 1) })} data-testid="blocked-remove"><XIcon /></Button>
            </li>
          ))}
          {calls.length === 0 && <li className="flex min-h-9 items-center px-2.5 text-xs text-muted-foreground pointer-coarse:min-h-12">{NOTHING_BLOCKED_HERE}</li>}
        </ul>
        {problem !== null && <p role="alert" className="text-xs text-destructive">{problem}</p>}
      </section>
      <EntryField
        label={COMMAND}
        placeholder={shell ? COMMAND_EXAMPLE : CALL_EXAMPLE}
        value={text}
        onChange={(next) => { setPicked(null); change({ text: next, from: next }) }}
        lists={shell ? lists : []}
        status={shell ? status : undefined}
        pick={({ id: command }) => { setPicked(command); change({ text: command, from: command }) }}
        said={said}
        own={name === null ? null : () => change({ calls: [...calls, { tool, scope: name }], text: "", from: "" })}
        none={shell ? NOTHING_RAN : ONLY_COMMANDS_LISTED}
        before={(
          <Select value={tool} onValueChange={(next) => { setTool(next); change({ text: "", from: "" }) }}>
            <SelectTrigger aria-label={TOOL} className={`w-28 max-sm:w-full ${TARGET}`} data-testid="blocked-tool"><SelectValue /></SelectTrigger>
            <SelectContent>{tools.map((known) => <SelectItem key={known} value={known} className={TARGET}>{known}</SelectItem>)}</SelectContent>
          </Select>
        )}
        focus
        testId="blocked-command"
      >
        {shell && (
          <div role="radiogroup" aria-label={HOW_MUCH} className="flex flex-col divide-y rounded-lg border" data-testid="blocked-reach">
            {[exact, start, program].map((reach, index) => (
              <label key={REACHES[index]} className="flex min-h-8 cursor-pointer items-center gap-2 px-2.5 py-1 text-sm has-checked:bg-primary/5 has-disabled:cursor-default has-disabled:text-muted-foreground has-focus-visible:ring-2 has-focus-visible:ring-ring pointer-coarse:min-h-11">
                <input
                  type="radio"
                  name={`${id}-reach`}
                  disabled={reach === undefined}
                  checked={reach !== undefined && reach.pattern === text.trim()}
                  onChange={() => { if (reach) change({ text: reach.pattern }) }}
                  onKeyDown={(event) => { if (event.key === "Enter") event.preventDefault() }}
                  className="size-4 shrink-0 accent-primary"
                  data-testid="blocked-reach-choice"
                />
                <span className="max-w-2/3 shrink-0 wrap-anywhere">{reach?.label ?? REACHES[index]}</span>
                {reach && <span className="ml-auto min-w-0 truncate font-mono text-xs text-muted-foreground" title={reach.pattern}>{reach.pattern}</span>}
              </label>
            ))}
          </div>
        )}
      </EntryField>
    </div>
  )
}
