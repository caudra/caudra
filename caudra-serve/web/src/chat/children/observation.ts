/** The tag the harness wraps what it shows a model in, which a reader does not need. */
const FRAMING = /^<\/?system-reminder>$/
const HEADING = /^#+\s*/

/** An observation's lines without the harness's framing. */
function lines(text: string): string[] {
  return text.split("\n").filter((line) => !FRAMING.test(line.trim()))
}

/** An observation as a reader skims it: its first line, unmarked, then the rest. */
export function observationParts(text: string): { title: string; body: string } {
  const kept = lines(text)
  const first = kept.findIndex((line) => line.trim() !== "")
  if (first < 0) return { title: "", body: "" }
  return { title: kept[first].trim().replace(HEADING, ""), body: kept.slice(first + 1).join("\n").trim() }
}
