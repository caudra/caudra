import type { LucideIcon } from "lucide-react-native"
import { Children, useRef, type ComponentRef, type ReactNode, type Ref } from "react"
import { Modal, Pressable, ScrollView, Text, useWindowDimensions, View } from "react-native"
import { KeyboardAvoidingView, useKeyboardState } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import type { Said } from "@/headless/use-control"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const FILL = { flex: 1 }
const SHEET_GAP_PX = 12
const MIN_BODY_FRACTION = 0.12
const END_TOLERANCE = 1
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

export function SheetTitle({ children, icon }: { children: ReactNode; icon?: LucideIcon }) {
  return <View className="flex-row items-center gap-2">
    {icon && <Icon icon={icon} size="sm" className="text-muted-foreground" />}
    <Text accessibilityRole="header" className="shrink text-base font-semibold text-foreground">{children}</Text>
  </View>
}

type FrameProps = { visible: boolean; onClose: () => void; testID: string; header: ReactNode; children?: ReactNode }
type ContentProps = { children?: ReactNode; footer?: ReactNode }

export function SheetFrame({ visible, onClose, testID, header, children }: FrameProps) {
  const insets = useSafeAreaInsets()
  const keyboardVisible = useKeyboardState(state => state.isVisible)
  return (
    <Modal visible={visible} transparent animationType="slide" statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
      <KeyboardAvoidingView behavior="padding" style={FILL}>
        <Pressable accessible={false} importantForAccessibility="no" style={FILL} className="bg-black/40" onPress={onClose} />
        <View testID={testID} className="max-h-[85%] rounded-t-2xl border-t border-border bg-background" style={{ paddingBottom: SHEET_GAP_PX + (keyboardVisible ? 0 : insets.bottom) }}>
          <View testID="sheet-header" className="flex-row items-center gap-2 border-b border-border px-4 py-1">
            <View className="min-w-0 flex-1 gap-1">{header}</View>
            <IconButton icon={icons.close} label={CLOSE_LABEL} onPress={onClose} />
          </View>
          {children}
        </View>
      </KeyboardAvoidingView>
    </Modal>
  )
}

export function SheetFooter({ children, divider = true }: { children: ReactNode; divider?: boolean }) {
  return <View testID="sheet-footer" className={`gap-2 px-4 pt-2 ${divider ? "border-t border-border" : ""}`}>{children}</View>
}

export type SheetScroll = ComponentRef<typeof ScrollView>

export function SheetContent({ children, footer, onEndReached, scrollRef }: ContentProps & { onEndReached?: () => void; scrollRef?: Ref<SheetScroll> }) {
  const { height } = useWindowDimensions()
  const hasBody = Children.toArray(children).length > 0
  const metrics = useRef({ viewport: 0, content: 0, offset: 0 })
  function measure(change: Partial<typeof metrics.current>) {
    const { viewport, content, offset } = Object.assign(metrics.current, change)
    if (viewport > 0 && content > 0 && offset + viewport >= content - END_TOLERANCE) onEndReached?.()
  }
  return <>
    {hasBody && <ScrollView testID="sheet-body" ref={scrollRef} className="shrink" style={{ minHeight: height * MIN_BODY_FRACTION }} keyboardShouldPersistTaps="handled" contentContainerClassName="gap-3 p-4"
      onLayout={onEndReached && (event => measure({ viewport: event.nativeEvent.layout.height }))}
      onContentSizeChange={onEndReached && ((_, content) => measure({ content }))}
      onScroll={onEndReached && (({ nativeEvent }) => measure({ offset: nativeEvent.contentOffset.y, viewport: nativeEvent.layoutMeasurement.height, content: nativeEvent.contentSize.height }))}
      scrollEventThrottle={onEndReached && 16}>
      {children}
    </ScrollView>}
    {footer && <SheetFooter divider={hasBody}>{footer}</SheetFooter>}
  </>
}

export function BottomSheet({ children, footer, ...frame }: FrameProps & ContentProps) {
  return <SheetFrame {...frame}><SheetContent footer={footer}>{children}</SheetContent></SheetFrame>
}
