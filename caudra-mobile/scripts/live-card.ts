/** Reads the app's live card from `adb shell dumpsys notification --noredact`. */

const RECORD = "NotificationRecord("
/** Each flag as a number, which older Android prints, and by its name, which Android 15 and later print. */
const ONGOING_EVENT = { bit: 0x2, name: "ONGOING_EVENT" }
const PROMOTED_ONGOING = { bit: 0x40000, name: "PROMOTED_ONGOING" }

export interface LiveCard {
  tag: string
  progress: number | null
  ongoing: boolean
  promoted: boolean
  style: string | null
  /** The status bar chip's text, which only Android 16 and later carry. */
  chip: string | null
}

export interface Bounds {
  left: number
  top: number
  right: number
  bottom: number
}

/** The screen bounds of the first node showing exactly `text` in an `adb exec-out uiautomator dump /dev/tty`. */
export function textBounds(dump: string, text: string): Bounds | null {
  const node = dump.split("<node ").find((attributes) => attributes.includes(` text="${text}"`))
  const match = node && /bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/.exec(node)
  if (!match) return null
  const [left, top, right, bottom] = match.slice(1).map(Number) as [number, number, number, number]
  return { left, top, right, bottom }
}

/** The live card `app` posts, or null when it shows none. */
export function liveCard(dump: string, app: string): LiveCard | null {
  const record = dump.split(RECORD).slice(1).find((block) => block.includes(`pkg=${app} `) && /tag=\S*:live:/.test(block))
  if (!record) return null
  const flags = /flags=(\S+)/.exec(record)?.[1] ?? ""
  const has = ({ bit, name }: { bit: number; name: string }) =>
    flags.startsWith("0x") ? (Number.parseInt(flags, 16) & bit) !== 0 : flags.split("|").includes(name)
  const progress = /android\.progress=\D*(\d+)/.exec(record)?.[1]
  return {
    tag: /tag=(\S+)/.exec(record)![1]!,
    progress: progress === undefined ? null : Number(progress),
    ongoing: has(ONGOING_EVENT),
    promoted: has(PROMOTED_ONGOING),
    style: /android\.template=\D*?(\w+Style)/.exec(record)?.[1] ?? null,
    chip: /android\.shortCriticalText=\w+ \(([^)]*)\)/.exec(record)?.[1] ?? null,
  }
}
