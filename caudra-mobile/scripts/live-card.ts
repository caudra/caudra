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
