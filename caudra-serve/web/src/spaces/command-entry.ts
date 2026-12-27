import type { Said } from "#web/spaces/entry-field"
import { blockedBy } from "@/spaces/text"

const REST = " *"
/** The longest pattern that a permission rule reads. */
const MOST_WORDS = 8
const JOINED = /[&|;\r\n]/
const QUOTED = /["'`]/
const OPEN_ARGUMENT = /[/=:@]\*(?: \*)?$/
const FILLS_THE_FIELD = "Picking one only fills the field."

/** How far a block goes: this very command, all that start with the same two words, or all of one program. */
export interface Reach {
  label: string
  pattern: string
}

const normalized = (command: string) => QUOTED.test(command) ? command.trim() : command.trim().replace(/\s+/g, " ")
const wordsOf = (command: string) => command.trim().replace(/(?:^|\s+)\*$/, "").split(/\s+/).filter(Boolean)
const isFlag = (word: string) => word.startsWith("-")

/** What a block of `command` can reach: only this command, all that start with the same two words, and all of its program.
 * One that makes no sense for it is undefined, and none is a wildcard alone. */
export function reachesOf(command: string): [exact?: Reach, start?: Reach, program?: Reach] {
  const words = wordsOf(command)
  const [program, verb] = words
  if (!program || program.includes("*") || JOINED.test(command)) return []
  const exact = normalized(command).replace(/\s+\*$/, "")
  if (QUOTED.test(program)) return command.includes("*") ? [] : [{ label: "Only this command", pattern: exact }]
  return [
    exact.includes("*") ? undefined : { label: "Only this command", pattern: exact },
    !verb || isFlag(verb) || QUOTED.test(verb) || verb.includes("*") ? undefined : { label: `Every ${program} ${verb}`, pattern: `${program} ${verb}${REST}` },
    { label: `Every ${program} command`, pattern: `${program}${REST}` },
  ]
}

/** What a pattern of the shell blocks, in words. */
export function patternWords(pattern: string): string {
  const words = wordsOf(pattern)
  if (pattern === "*") return "Every command"
  if (OPEN_ARGUMENT.test(pattern)) return pattern.endsWith(REST) ? "Matches the rest of one argument and any later arguments" : "Matches the rest of the last argument"
  if (!pattern.endsWith(REST)) return "Only this command"
  return words.length === 1 ? `Every ${words[0]} command` : `Every ${words.join(" ")}`
}

/** What the field says of `text`, and the pattern it adds, null while it cannot add it. `picked` is the command that the list
 * put there. */
export function sayCommand(text: string, { names, above, picked }: { names: string[]; above: { space: string; names: string[] }[]; picked: string | null }): { said: Said; name: string | null } {
  const pattern = normalized(text)
  const say = (text: string, right?: string) => ({ said: { text, ...(right !== undefined && { fixes: [{ label: `Use ${right}`, take: right }] }) }, name: pattern })
  const wrong = (text: string, right?: string) => ({ said: { ...say(text, right).said, wrong: true }, name: null })
  /** Tells that a pick blocks nothing, also below a list of what is blocked. */
  const onlyFilled = `${FILLS_THE_FIELD} ${names.length === 0 ? "Nothing is blocked yet." : "It is not blocked yet."}`
  if (pattern === "") return { said: { text: names.length === 0 ? onlyFilled : FILLS_THE_FIELD }, name: null }
  if (names.includes(pattern)) return { said: { text: "This is blocked here already." }, name: null }
  const words = wordsOf(pattern)
  if (words.length === 0) return wrong("A * alone would block every command. Start with the name of a program.")
  if (JOINED.test(text.trim())) return wrong("Write one command. In a line with several, Caudra checks each one by itself.", text.trim().split(JOINED)[0]?.trim() || undefined)
  if (pattern.includes("*") && QUOTED.test(pattern)) return wrong("A pattern with * can't contain quotes. Use the words before them followed by *.", reachesOf(pattern)[1]?.pattern)
  if (pattern.includes("*") && pattern.split(" ").length > MOST_WORDS) return wrong(`A pattern can have at most ${MOST_WORDS} words, including *.`, reachesOf(pattern)[1]?.pattern)
  if (/[^\s/=:@]\*$/.test(pattern)) return wrong("The * needs a space before it.", pattern.includes("**") ? undefined : `${pattern.slice(0, -1)}${REST}`)
  const star = words.indexOf("*")
  if (star >= 0) return wrong("A * works only at the end.", star ? `${words.slice(0, star).join(" ")}${REST}` : undefined)
  const outer = above.find((level) => level.names.includes(pattern))
  if (outer) return say(`${blockedBy(outer.space)}.`)
  if (pattern === picked) return say(onlyFilled)
  if (OPEN_ARGUMENT.test(pattern)) return say(`${patternWords(pattern)}. Not added yet.`)
  if (pattern.endsWith(REST)) return say(`Blocks ${words.join(" ")} with or without arguments. Not added yet.`)
  if (words.length <= 2 && !QUOTED.test(pattern)) return say(`This blocks only "${pattern}" with nothing after it.`, `${pattern}${REST}`)
  return say("Blocks only this exact command. Not added yet.")
}
