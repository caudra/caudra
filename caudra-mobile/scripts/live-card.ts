/** Reads the app's live card from `adb shell dumpsys notification --noredact`. */

const RECORD = "NotificationRecord("
const FLAG_ONGOING_EVENT = 0x2
const FLAG_PROMOTED_ONGOING = 0x40000

export interface LiveCard {
  tag: string
  progress: number | null
  ongoing: boolean
  promoted: boolean
  style: string | null
}

/** The live card `app` posts, or null when it shows none. */
export function liveCard(dump: string, app: string): LiveCard | null {
  const record = dump.split(RECORD).slice(1).find((block) => block.includes(`pkg=${app} `) && /tag=\S*:live:/.test(block))
  if (!record) return null
  const flags = Number.parseInt(/flags=0x([\da-f]+)/i.exec(record)?.[1] ?? "0", 16)
  const progress = /android\.progress=\D*(\d+)/.exec(record)?.[1]
  return {
    tag: /tag=(\S+)/.exec(record)![1]!,
    progress: progress === undefined ? null : Number(progress),
    ongoing: (flags & FLAG_ONGOING_EVENT) !== 0,
    promoted: (flags & FLAG_PROMOTED_ONGOING) !== 0,
    style: /android\.template=\D*?(\w+Style)/.exec(record)?.[1] ?? null,
  }
}
