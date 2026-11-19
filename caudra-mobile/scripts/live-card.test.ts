import { expect, test } from "bun:test"

import { liveCard, textBounds } from "./live-card"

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
        android.shortCriticalText=String (1/3)
        android.template=String (android.app.Notification$ProgressStyle)`

test.each([
  ["0x10", "0x40002"],
  ["AUTO_CANCEL", "ONGOING_EVENT|PROMOTED_ONGOING"],
])("reads the live card's progress and flags among the app's notifications (%s)", (alertFlags, cardFlags) => {
  const dump = `NOTIFICATION MANAGER (dumpsys notification)\n  Notification List:\n${record(APP, "server-1:alert", alertFlags, "")}${record(APP, TAG, cardFlags, PROGRESS)}`
  expect(liveCard(dump, APP)).toEqual({ tag: TAG, progress: 1, ongoing: true, promoted: true, style: "ProgressStyle", chip: "1/3" })
})

test("a card from before Android 16 has no chip", () => {
  expect(liveCard(record(APP, TAG, "0x2", "        android.progress=Integer (1)"), APP)?.chip).toBeNull()
})

test.each(["0x2", "ONGOING_EVENT|SILENT"])("an ordinary ongoing card is not promoted (%s)", (flags) => {
  expect(liveCard(record(APP, TAG, flags, PROGRESS), APP)).toMatchObject({ ongoing: true, promoted: false })
})

test.each(["0x0", "0"])("a card without flags is not ongoing (%s)", (flags) => {
  expect(liveCard(record(APP, TAG, flags, PROGRESS), APP)?.ongoing).toBe(false)
})

const SHADE = `<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0"><node index="0" text="Step 2 of 3: Fix the bug and more" bounds="[0,0][10,10]" /><node index="1" text="Step 2 of 3: Fix the bug" resource-id="android:id/text" bounds="[179,917][453,960]" /></hierarchy>`

test("finds the bounds of the node showing exactly the text", () => {
  expect(textBounds(SHADE, "Step 2 of 3: Fix the bug")).toEqual({ left: 179, top: 917, right: 453, bottom: 960 })
})

test("finds no bounds for text the screen does not show", () => {
  expect(textBounds(SHADE, "Step 3 of 3: Run the tests")).toBeNull()
})

test("finds no card from another app or among alerts", () => {
  expect(liveCard(record("other.app", TAG, "0x2", PROGRESS) + record(APP, "server-1:finished", "0x10", ""), APP)).toBeNull()
})
