import type { Said } from "#web/spaces/entry-field"

const REST = " *"
/** The longest pattern that a permission rule reads. */
const MOST_WORDS = 8
const JOINED = /&&|\|\|?|;/
const FILLS_THE_FIELD = "Picking one only fills the field."

/** How far a block goes: this very command, all that start with the same two words, or all of one program. */
export interface Reach {
  label: string
  pattern: string
}

const wordsOf = (command: string) => command.trim().replace(/\s*\*$/, "").split(/\s+/).filter(Boolean)
const isFlag = (word: string) => word.startsWith("-")

/** What a block of `command` can reach: only this command, all that start with the same two words, and all of its program.
 * One that makes no sense for it is undefined, and none is a wildcard alone. */
export function reachesOf(command: string): [exact?: Reach, start?: Reach, program?: Reach] {
  const words = wordsOf(command)
  const [program, verb] = words
  if (program === undefined || JOINED.test(command)) return []
  return [
    { label: "Only this command", pattern: words.join(" ") },
    verb === undefined || isFlag(verb) ? undefined : { label: `Every ${program} ${verb}`, pattern: `${program} ${verb}${REST}` },
    { label: `Every ${program} command`, pattern: `${program}${REST}` },
  ]
}

/** What a pattern of the shell blocks, in words. */
export function patternWords(pattern: string): string {
  const words = wordsOf(pattern)
  if (!pattern.endsWith(REST)) return "Only this command"
  return words.length === 1 ? `Every ${words[0]} command` : `Every ${words.join(" ")}`
}

/** What the field says of `text`, and the pattern it adds, null while it cannot add it. `picked` is the command that the list
 * put there. */
export function sayCommand(text: string, { names, above, picked }: { names: string[]; above: { space: string; names: string[] }[]; picked: string | null }): { said: Said; name: string | null } {
  const pattern = text.trim().replace(/\s+/g, " ")
  const say = (text: string, right?: string) => ({ said: { text, ...(right !== undefined && { fixes: [{ label: `Use ${right}`, take: right }] }) }, name: pattern })
  const wrong = (text: string, right?: string) => ({ said: { ...say(text, right).said, wrong: true }, name: null })
  /** Tells that a pick blocks nothing, also below a list of what is blocked. */
  const onlyFilled = `${FILLS_THE_FIELD} ${names.length === 0 ? "Nothing is blocked yet." : "It is not blocked yet."}`
  if (pattern === "") return { said: { text: names.length === 0 ? onlyFilled : FILLS_THE_FIELD }, name: null }
  if (names.includes(pattern)) return { said: { text: "This is blocked here already." }, name: null }
  const words = wordsOf(pattern)
  if (words.length === 0) return wrong("A * alone would block every command. Start with the name of a program.")
  if (JOINED.test(pattern)) return wrong("Write one command. In a line with several, Caudra checks each one by itself.", pattern.split(JOINED)[0]!.trim())
  if (words.length > MOST_WORDS) return wrong(`A block can have at most ${MOST_WORDS} words.`, reachesOf(pattern)[1]?.pattern)
  if (/[^\s/]\*$/.test(pattern)) return wrong("The * needs a space before it.", `${words.join(" ")}${REST}`)
  if (words.some((word) => word === "*")) return wrong("A * works only at the end.", `${words.slice(0, words.indexOf("*")).join(" ")}${REST}`)
  const outer = above.find((level) => level.names.includes(pattern))
  if (outer) return say(`${outer.space} blocks this already.`)
  if (pattern === picked) return say(onlyFilled)
  if (pattern.endsWith(REST)) return say(`Blocks ${words.join(" ")} and whatever comes after it. Not added yet.`)
  if (words.length <= 2) return say(`This blocks only "${pattern}" with nothing after it.`, `${pattern}${REST}`)
  return say("Blocks only this exact command. Not added yet.")
}
