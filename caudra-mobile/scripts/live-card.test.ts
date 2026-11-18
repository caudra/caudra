import { expect, test } from "bun:test"

import { liveCard } from "./live-card"

const APP = "ai.caudra.app.debug"
const TAG = "server-1:live:self:0190abcd"

function record(pkg: string, tag: string, flags: string, extras: string): string {
  return `  NotificationRecord(0x0a1b2c3d: pkg=${pkg} user=UserHandle{0} id=0 tag=${tag} importance=2 key=0|${pkg}|0|${tag}|10190: Notification(channel=caudra.live shortcut=null contentView=null vibrate=null sound=null defaults=0x0 flags=${flags} color=0x00000000 category=progress actions=2 vis=PRIVATE))
      uid=10190 userId=0
      extras={
${extras}
      }
`
}

const PROGRESS = `        android.title=String (Fix the login page)
        android.progress=Integer (1)
        android.template=String (android.app.Notification$ProgressStyle)`

test("reads the live card's progress and flags among the app's notifications", () => {
  const dump = `NOTIFICATION MANAGER (dumpsys notification)\n  Notification List:\n${record(APP, "server-1:alert", "0x10", "")}${record(APP, TAG, "0x40002", PROGRESS)}`
  expect(liveCard(dump, APP)).toEqual({ tag: TAG, progress: 1, ongoing: true, promoted: true, style: "ProgressStyle" })
})

test("an ordinary ongoing card is not promoted", () => {
  expect(liveCard(record(APP, TAG, "0x2", PROGRESS), APP)?.promoted).toBe(false)
})

test("finds no card from another app or among alerts", () => {
  expect(liveCard(record("other.app", TAG, "0x2", PROGRESS) + record(APP, "server-1:finished", "0x10", ""), APP)).toBeNull()
})
