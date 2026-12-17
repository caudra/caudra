import { useLayoutEffect, useRef, useState } from "react"
import { ActivityIndicator, AppState, Text, TextInput, View } from "react-native"

import { ConfirmNeeded, RevisionChanged, type AppsApi, type AppTool, type CallOutcome, type ConfirmRequest } from "@/apps/api"
import { boundText, grantText, shortDigest } from "@/apps/text"
import { Buttons, SheetContent } from "~/asks/controls"
import { Button } from "~/ui/button"
import { Notice } from "~/ui/notice"

export const APP_CHANGED = "The app changed. Check its details before running a tool again."
export const INVALID_INPUT = "Enter valid JSON. Use {} if the tool needs no input."
export const APPROVAL_FAILED = "The confirmation no longer matches this call. Start again from the app details."
export const CALL_FAILED = "No result received. Check recent runs before trying again."
const MAX_INPUT_BYTES = 256 * 1024
const INPUT_TOO_LARGE = "The input exceeds 256 KB."
const BACK = "Back to app"
const INPUT = "Input (JSON)"
const REVIEW = "Review call"
const RUN = "Run tool"
const ALLOW = "Allow once"
const DECLINE = "Decline"
const EDIT = "Edit input"
const SCROLL = "Scroll to the end to review the full call."
const DESTRUCTIVE = "This tool may delete or overwrite data."
const WRITES = "This tool can change data."
const READ_ONLY = "This tool is read-only."
const RESULT = "Result"
const PENDING = "Waiting for a result. Closing this view may not stop the tool."

export type ToolSelection = { api: AppsApi; app: string; revision: string; tool: AppTool }
type Review = { stage: "review"; input: unknown; request?: ConfirmRequest; round: number }
type Step = { stage: "edit"; error?: string } | Review | { stage: "running" } | { stage: "result"; outcome: CallOutcome } | { stage: "failed"; message: string }

export function orderedJson(value: unknown): string {
  return JSON.stringify(value, (_, item: unknown) => {
    if (!item || typeof item !== "object" || Array.isArray(item)) return item
    return Object.fromEntries(Object.entries(item).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0))
  })
}

function Json({ value }: { value: unknown }) {
  const text = JSON.stringify(value, null, 2).replace(/[\u061c\u200b-\u200f\u2028-\u202e\u2066-\u2069\ufeff]/g, (char) => `\\u${char.charCodeAt(0).toString(16)}`)
  return <Text selectable className="rounded-lg border border-border p-3 font-mono text-sm text-foreground">{text}</Text>
}

export function ReviewCall({ review, tool, run, cancel }: { review: Review; tool: AppTool; run: () => void; cancel: () => void }) {
  const [seen, setSeen] = useState(false)
  const sent = useRef(false)
  const { request } = review
  const destructive = tool.destructive || request?.destructive
  const description = request?.description ?? tool.description
  function submit() {
    if (!seen || sent.current) return
    sent.current = true
    run()
  }
  return <SheetContent onEndReached={seen ? undefined : () => setSeen(true)} footer={<>
    {!seen && <Text className="text-sm text-muted-foreground">{SCROLL}</Text>}
    <Buttons>
      <Button label={request ? DECLINE : EDIT} onPress={cancel} />
      <Button label={request ? ALLOW : RUN} tone={destructive ? "destructive" : "primary"} disabled={!seen} onPress={submit} />
    </Buttons>
  </>}>
    {description !== "" && <Text className="text-sm text-foreground">{description}</Text>}
    {destructive ? <Notice tone="danger" text={DESTRUCTIVE} /> : request || !tool.read_only ? <Notice tone="warning" text={WRITES} /> : <Text className="text-sm text-muted-foreground">{READ_ONLY}</Text>}
    {request?.connections.map((connection) => <View key={connection.role} className="gap-1 rounded-lg border border-border p-3">
      <Text className="text-sm font-medium text-foreground">{boundText(connection)}</Text>
      <Text selectable className="text-sm text-muted-foreground">{`Connection ${connection.connection}, role ${connection.role}: ${grantText(connection)}`}</Text>
    </View>)}
    <Text className="text-sm font-semibold text-foreground">{INPUT}</Text>
    <Json value={request ? request.input : review.input} />
  </SheetContent>
}

export function ToolRunner({ selection, back, reload }: { selection: ToolSelection; back: () => void; reload: () => void }) {
  const { app, api, revision, tool } = selection
  const [draft, setDraft] = useState("{}")
  const [step, setStep] = useState<Step>({ stage: "edit" })
  const lifetime = useRef<AbortController | null>(null)

  useLayoutEffect(() => {
    const controller = new AbortController()
    lifetime.current = controller
    const subscription = AppState.addEventListener("change", (state) => {
      if (state === "active") return
      controller.abort()
      back()
    })
    return () => {
      subscription.remove()
      controller.abort()
    }
  }, [back])

  function review() {
    if (new TextEncoder().encode(draft).length > MAX_INPUT_BYTES) {
      setStep({ stage: "edit", error: INPUT_TOO_LARGE })
      return
    }
    try {
      const input: unknown = JSON.parse(draft, (_, value: unknown) => {
        if (typeof value === "number" && !Number.isFinite(value)) throw new Error(INVALID_INPUT)
        return value
      })
      setStep({ stage: "review", input, round: 0 })
    } catch {
      setStep({ stage: "edit", error: INVALID_INPUT })
    }
  }

  async function run({ input, request, round }: Review) {
    const signal = lifetime.current?.signal
    if (!signal || signal.aborted || AppState.currentState !== "active") return
    setStep({ stage: "running" })
    const call = { revision, tool: tool.name, input }
    try {
      const outcome = await api.call(app, request ? { ...call, confirm: "once", approval: request.approval } : call, signal)
      if (!signal.aborted) setStep({ stage: "result", outcome })
    } catch (error) {
      if (signal.aborted) return
      if (error instanceof RevisionChanged) {
        setStep({ stage: "failed", message: APP_CHANGED })
        reload()
      } else if (error instanceof ConfirmNeeded) {
        const next = error.request
        if (next.approval === request?.approval || next.tool !== tool.name || orderedJson(next.input) !== orderedJson(input)) {
          setStep({ stage: "failed", message: APPROVAL_FAILED })
          return
        }
        setStep({ stage: "review", input, request: next, round: round + 1 })
      } else {
        setStep({ stage: "failed", message: CALL_FAILED })
      }
    }
  }

  return <>
    <Text accessibilityRole="header" className="px-4 pt-3 text-sm font-semibold text-foreground">{`${tool.name} · ${shortDigest(revision)}`}</Text>
    {step.stage === "review" ? <ReviewCall key={step.round} review={step} tool={tool} run={() => void run(step)} cancel={step.request ? back : () => setStep({ stage: "edit" })} /> :
      <SheetContent key={step.stage} footer={<Buttons>
        <Button label={BACK} onPress={back} />
        {step.stage === "edit" && <Button label={REVIEW} tone="primary" onPress={review} />}
        {step.stage === "result" && <Button label={EDIT} onPress={() => setStep({ stage: "edit" })} />}
      </Buttons>}>
        {step.stage === "edit" && <>
          {tool.description !== "" && <Text className="text-sm text-muted-foreground">{tool.description}</Text>}
          <Text className="text-sm font-medium text-foreground">{INPUT}</Text>
          <TextInput accessibilityLabel={INPUT} value={draft} onChangeText={(text) => { setDraft(text); setStep({ stage: "edit" }) }}
            multiline autoCapitalize="none" autoCorrect={false} autoComplete="off" textAlignVertical="top"
            className="min-h-28 rounded-lg border border-border p-3 font-mono text-base text-foreground" />
          {step.error && <Notice tone="danger" text={step.error} />}
        </>}
        {step.stage === "running" && <><ActivityIndicator /><Text className="text-sm text-muted-foreground">{PENDING}</Text></>}
        {step.stage === "failed" && <Notice tone="danger" text={step.message} />}
        {step.stage === "result" && (step.outcome.ok ? <>
          <Text className="text-sm font-semibold text-foreground">{RESULT}</Text>
          <Json value={step.outcome.value} />
        </> : <Notice tone="danger" text={`${step.outcome.error.kind}: ${step.outcome.error.message}`} />)}
      </SheetContent>}
  </>
}
