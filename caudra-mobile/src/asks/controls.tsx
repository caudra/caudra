import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { Modal, Pressable, ScrollView, Text, View } from "react-native"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import type { Said } from "@/headless/use-control"
import { Icon } from "~/ui/icon"

const FILL = { flex: 1 }
const SHEET_GAP_PX = 12
const CLOSE_LABEL = "Close"
const PICKED = "●"
const UNPICKED = "○"
const CHECKED = "☑"
const UNCHECKED = "☐"

export type Tone = "primary" | "outline" | "ghost" | "destructive"

const BUTTON_CLASSES: Record<Tone, string> = {
  primary: "bg-primary",
  outline: "border border-border",
  ghost: "",
  destructive: "bg-destructive",
}
const LABEL_CLASSES: Record<Tone, string> = {
  primary: "text-primary-foreground",
  outline: "text-foreground",
  ghost: "text-foreground",
  destructive: "text-white",
}

export function SheetButton({ label, icon, onPress, tone = "outline", disabled = false, testID }: { label: string; icon?: LucideIcon; onPress: () => void; tone?: Tone; disabled?: boolean; testID?: string }) {
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      className={`min-h-11 flex-row items-center justify-center gap-1.5 rounded-md px-4 ${BUTTON_CLASSES[tone]} ${disabled ? "opacity-50" : ""}`}
    >
      {icon && <Icon icon={icon} size="sm" className={LABEL_CLASSES[tone]} />}
      <Text className={`text-sm font-medium ${LABEL_CLASSES[tone]}`}>{label}</Text>
    </Pressable>
  )
}

/** A choice among options: a radio, or a checkbox where several may be picked. */
export function OptionRow({ label, description, picked, many, disabled = false, onPress }: { label: string; description?: string | null; picked: boolean; many: boolean; disabled?: boolean; onPress: () => void }) {
  return (
    <Pressable
      accessibilityRole={many ? "checkbox" : "radio"}
      accessibilityLabel={label}
      accessibilityHint={description ?? undefined}
      accessibilityState={{ checked: picked, disabled }}
      disabled={disabled}
      onPress={onPress}
      className={`min-h-11 flex-row items-start gap-3 py-1 ${disabled ? "opacity-50" : ""}`}
    >
      <Text className="text-base text-primary">{many ? (picked ? CHECKED : UNCHECKED) : picked ? PICKED : UNPICKED}</Text>
      <View className="min-w-0 flex-1">
        <Text className="text-base text-foreground">{label}</Text>
        {description ? <Text className="text-xs text-muted-foreground">{description}</Text> : null}
      </View>
    </Pressable>
  )
}

export function ErrorText({ text }: { text: string | null | undefined }) {
  return text ? (
    <Text accessibilityRole="alert" className="text-xs text-destructive">
      {text}
    </Text>
  ) : null
}

/** What a control said last: its result, or the refusal in the owner's words. */
export function SaidLine({ said }: { said: Said }) {
  if (said === null) return null
  return said.failed ? <ErrorText text={said.text} /> : <Text accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">{said.text}</Text>
}

export function Buttons({ children }: { children: ReactNode }) {
  return <View className="flex-row flex-wrap gap-2">{children}</View>
}

/** A sheet from the bottom of the screen, above the keyboard; a tap above it or Back closes it. */
export function BottomSheet({ visible, onClose, testID, children }: { visible: boolean; onClose: () => void; testID: string; children: ReactNode }) {
  const insets = useSafeAreaInsets()
  return (
    <Modal visible={visible} transparent animationType="slide" statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
      <KeyboardAvoidingView behavior="padding" style={FILL}>
        <Pressable accessibilityLabel={CLOSE_LABEL} style={FILL} className="bg-black/40" onPress={onClose} />
        <View testID={testID} className="max-h-[85%] rounded-t-2xl border-t border-border bg-background" style={{ paddingBottom: insets.bottom + SHEET_GAP_PX }}>
          <ScrollView keyboardShouldPersistTaps="handled" contentContainerClassName="gap-3 p-4">
            {children}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  )
}
