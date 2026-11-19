import { useMemo, useState } from "react"
import { ScrollView, Text, View } from "react-native"

import type { PermissionOption } from "@agentclientprotocol/sdk"
import type { Clipped } from "@/chat/budget"
import type { DiffLine } from "@/chat/diff"
import { cutNote, permissionReview, type Answer, type PermissionAction, type PermissionAsk } from "@/headless/asks"
import { Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { icons } from "~/ui/icons"

const WORKDIR = "Working directory"
const WHOLE_FILE = "Whole file"
const OTHER_INPUT = "Other input"
const THIS_CALL_ONLY = "This decision applies to this call only."
const REVIEW_ON_COMPUTER = "Review on the computer to allow this call."
const REMEMBER = "Remember a decision"
const BLOCK = "max-h-72 rounded-md bg-muted"
const DIFF_STYLES = {
  same: "text-muted-foreground",
  added: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  removed: "bg-red-500/10 text-red-700 dark:text-red-300",
} as const
const DIFF_MARKS = { same: " ", added: "+", removed: "-" } as const

function CutNote({ clipped }: { clipped: Clipped<unknown> }) {
  if (clipped.hidden === 0 && !clipped.uncounted) return null
  return <Text testID="permission-cut" className="text-xs text-muted-foreground">{cutNote(clipped.hidden, clipped.uncounted)}</Text>
}

/** Text that wraps and keeps its line breaks, scrolling down inside the sheet, never sideways. */
function Block({ clipped, testID }: { clipped: Clipped<string>; testID: string }) {
  return (
    <>
      <ScrollView nestedScrollEnabled className={BLOCK} contentContainerClassName="p-2">
        <Text testID={testID} selectable className="font-mono text-xs text-foreground">{clipped.shown}</Text>
      </ScrollView>
      <CutNote clipped={clipped} />
    </>
  )
}

function DiffBlock({ lines }: { lines: Clipped<DiffLine[]> }) {
  return (
    <>
      <ScrollView nestedScrollEnabled className={BLOCK} contentContainerClassName="py-2">
        <Text testID="permission-diff" selectable className="font-mono text-xs">
          {lines.shown.map((line, index) => (
            <Text key={index} className={DIFF_STYLES[line.kind]}>
              {index > 0 ? "\n" : ""}
              {DIFF_MARKS[line.kind]} {line.text}
            </Text>
          ))}
        </Text>
      </ScrollView>
      <CutNote clipped={lines} />
    </>
  )
}

function Action({ action }: { action: PermissionAction }) {
  if (action.kind === "command") {
    return (
      <>
        <Block clipped={action.command} testID="permission-command" />
        {action.workdir !== null && <Text selectable className="text-sm text-muted-foreground">{WORKDIR}: <Text className="font-mono text-foreground">{action.workdir}</Text></Text>}
      </>
    )
  }
  return (
    <View className="gap-1">
      <Text selectable className="font-mono text-sm text-foreground">
        {action.path}
        {action.wholeFile && <Text className="font-sans text-muted-foreground">{`  ${WHOLE_FILE}`}</Text>}
      </Text>
      <DiffBlock lines={action.lines} />
    </View>
  )
}

/** A permission ask as the sheet shows it: what the call runs or writes, the
 * rest of its input, its targets and the server's notes on its scopes. Only
 * a call shown whole may be allowed, and a lasting grant waits for a second press. */
export function PermissionCard({ ask, answer, asker }: { ask: PermissionAsk; answer: Answer; asker: string }) {
  const [confirm, setConfirm] = useState<{ ask: PermissionAsk; option: PermissionOption } | null>(null)
  const { faithful, title, targets, action, input, notes } = useMemo(() => permissionReview(ask), [ask])
  const once = ask.options.find((option) => option.kind === "allow_once")
  const deny = ask.options.find((option) => option.kind === "reject_once")
  const select = (option: PermissionOption) => answer(ask.requestId, { outcome: { outcome: "selected", optionId: option.optionId } })
  const lasting = ask.options.filter((option) => option.kind === "allow_always" || option.kind === "reject_always")
  return (
    <>
      <Text className="text-sm text-muted-foreground">Requested by {asker}</Text>
      <Text className="text-base font-semibold text-foreground">{title}</Text>
      {action && <Action action={action} />}
      {input && <>
        <Text className="text-sm text-muted-foreground">{OTHER_INPUT}</Text>
        <Block clipped={input} testID="permission-input" />
      </>}
      {notes && <Block clipped={notes} testID="permission-notes" />}
      {targets.map(({ heading, target }, index) => (
        <View key={index} className="gap-1">
          <Text selectable className="text-sm text-muted-foreground">{heading}</Text>
          <Block clipped={target} testID="permission-target" />
        </View>
      ))}
      <Text testID="permission-lifetime" className="text-sm text-muted-foreground">{faithful ? THIS_CALL_ONLY : REVIEW_ON_COMPUTER}</Text>
      <ErrorText text={ask.policyDenied} />
      <Buttons>
        {faithful && once && <SheetButton testID="permission-allow_once" tone="primary" icon={icons.approve} label="Allow once" onPress={() => select(once)} />}
        <SheetButton testID="permission-reject_once" icon={icons.deny} label="Deny" onPress={() => deny ? select(deny) : answer(ask.requestId, { outcome: { outcome: "cancelled" } })} />
      </Buttons>
      {faithful && lasting.length > 0 && <>
        <Text className="text-sm text-muted-foreground">{REMEMBER}</Text>
        {lasting.map((option) => <SheetButton key={option.optionId} label={option.name} onPress={() => setConfirm({ ask, option })} />)}
        {confirm?.ask === ask && <Buttons>
          <SheetButton label={`Confirm: ${confirm.option.name}`} onPress={() => select(confirm.option)} />
          <SheetButton label="Cancel" onPress={() => setConfirm(null)} />
        </Buttons>}
      </>}
    </>
  )
}
