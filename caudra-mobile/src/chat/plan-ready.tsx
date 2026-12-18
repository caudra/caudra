import { useEffect, useState } from "react"
import { Alert, Pressable, Text, View } from "react-native"

import { IMPLEMENT_PLAN_FEATURE, PLAN_READY_TEXTS } from "@/acp/controls"
import { BTW_FEATURE } from "@/acp/btw"
import { ABOUT_PLAN } from "@/store/btw"
import { CANCEL_LABEL } from "@/controls/model"
import { errorMessage } from "@/lib/error-message"
import { sessionAttention } from "@/sessions/organization"
import { sessionFeatures, useApp } from "@/store"
import { nativeNotifier } from "~/servers/notifier"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

function PlanChoice({ label, hint, primary, disabled, onPress, testID }: { label: string; hint: string; primary: boolean; disabled: boolean; onPress: () => void; testID: string }) {
  const foreground = primary ? "text-primary-foreground" : "text-foreground"
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      className={`min-h-11 justify-center gap-0.5 rounded-md px-4 py-2 ${primary ? "bg-primary" : "border border-border"} ${disabled ? "opacity-50" : ""}`}
    >
      <Text className={`text-sm font-medium ${foreground}`}>{label}</Text>
      <Text className={`text-xs opacity-80 ${foreground}`}>{hint}</Text>
    </Pressable>
  )
}

/** Offers what to do with the plan the session finished in Plan, while it waits on nothing else,
 * and takes a choice only while the session is `ready`: writable from here and loaded. Refine
 * hides it until the plan stops waiting, and calls `onRefine` to leave the person in the
 * message box. */
export function PlanReady({ sessionId, ready, onRefine }: { sessionId: string; ready: boolean; onRefine: () => void }) {
  const waiting = useApp((state) => sessionAttention(state, sessionId) === "plan")
  const offered = useApp((state) => sessionFeatures(state, sessionId).includes(IMPLEMENT_PLAN_FEATURE))
  const implementPlan = useApp((state) => state.implementPlan)
  const asks = useApp(state => sessionFeatures(state, sessionId).includes(BTW_FEATURE))
  const open = useApp(state => state.setBtwOpen)
  const [refining, setRefining] = useState(false)
  const [collapsed, setCollapsed] = useState(false)
  const [implementing, setImplementing] = useState(false)
  useEffect(() => {
    if (!waiting) {
      setRefining(false)
      setCollapsed(false)
    }
  }, [waiting])
  if (!waiting || !offered || refining) return null

  async function implement(clearContext: boolean) {
    setImplementing(true)
    try {
      const warning = await implementPlan(sessionId, clearContext)
      if (warning !== null) nativeNotifier.message(warning)
    } catch (error) {
      Alert.alert(PLAN_READY_TEXTS.failed, errorMessage(error))
    } finally {
      setImplementing(false)
    }
  }

  function confirmClear() {
    Alert.alert(PLAN_READY_TEXTS.clear, PLAN_READY_TEXTS.clearHint, [
      { text: CANCEL_LABEL, style: "cancel" },
      { text: PLAN_READY_TEXTS.clear, style: "destructive", onPress: () => void implement(true) },
    ])
  }

  function refine() {
    setRefining(true)
    onRefine()
  }

  const choices = [
    { label: PLAN_READY_TEXTS.implement, hint: PLAN_READY_TEXTS.implementHint, choose: () => void implement(false), testID: "plan-implement" },
    { label: PLAN_READY_TEXTS.clear, hint: PLAN_READY_TEXTS.clearHint, choose: confirmClear, testID: "plan-clear-implement" },
    { label: PLAN_READY_TEXTS.refine, hint: PLAN_READY_TEXTS.refineHint, choose: refine, testID: "plan-refine" },
  ]
  return (
    <View testID="plan-ready" className="mx-3 mb-2 gap-2 rounded-md border border-border bg-background px-3 py-2">
      <View className="flex-row flex-wrap items-center gap-2">
        <Pressable accessibilityRole="button" accessibilityState={{ expanded: !collapsed }}
          accessibilityHint={collapsed ? PLAN_READY_TEXTS.unfold : PLAN_READY_TEXTS.fold}
          className="min-h-11 flex-row items-center gap-1.5 rounded-md active:bg-accent" onPress={() => setCollapsed(!collapsed)}>
          <Icon icon={icons.attention.plan} size="sm" />
          <Text className="text-sm font-medium text-foreground">{PLAN_READY_TEXTS.title}</Text>
          <Icon icon={collapsed ? icons.forward : icons.down} size="sm" />
        </Pressable>
        {asks && <Pressable testID="plan-ask" accessibilityRole="button" accessibilityHint={PLAN_READY_TEXTS.askHint}
          disabled={!ready || implementing} accessibilityState={{ disabled: !ready || implementing }} onPress={() => open(sessionId, ABOUT_PLAN)}
          className="ml-auto min-h-11 flex-row items-center gap-1 rounded-md px-2 active:bg-accent disabled:opacity-50">
          <Icon icon={icons.question} size="sm" />
          <Text className="text-sm font-medium text-foreground">{PLAN_READY_TEXTS.ask}</Text>
        </Pressable>}
      </View>
      {!collapsed && choices.map(({ label, hint, choose, testID }, index) => (
        <PlanChoice key={label} label={label} hint={hint} primary={index === 0} disabled={!ready || implementing} onPress={choose} testID={testID} />
      ))}
    </View>
  )
}
