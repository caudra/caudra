/** Reads whether Android shows the status and navigation bars from `adb shell dumpsys window displays`. */

const SOURCE = /^\s*InsetsSource id=\S+ type=(statusBars|navigationBars) .*\bvisible=(true|false)\b/gm

export interface SystemBars {
  status: boolean
  navigation: boolean
}

/** The first display's bars, or null when the dump lists either bar for none. */
export function systemBars(dump: string): SystemBars | null {
  const shown = new Map<string, boolean>()
  for (const [, type, visible] of dump.matchAll(SOURCE)) {
    if (type && !shown.has(type)) shown.set(type, visible === "true")
  }
  const status = shown.get("statusBars")
  const navigation = shown.get("navigationBars")
  return status === undefined || navigation === undefined ? null : { status, navigation }
}
