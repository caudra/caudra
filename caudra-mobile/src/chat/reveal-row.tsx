import { useMemo, useRef, useState, type ReactNode } from "react"
import { Animated, PanResponder, Pressable, Text, View } from "react-native"

import { REVEAL_PX, revealedAfter, revealOffset, SWIPE_SLOP } from "~/chat/reveal"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { useScreenReader } from "~/ui/screen-reader"

export const MORE = "More"

function MoreButton({ label, onPress }: { label: string; onPress: () => void }) {
  return (
    <Pressable
      testID="row-more"
      accessibilityRole="button"
      accessibilityLabel={label}
      onPress={onPress}
      className="min-h-11 flex-row items-center justify-center gap-1 rounded-md bg-secondary px-2"
    >
      <Icon icon={icons.menu} size="sm" className="text-secondary-foreground" />
      <Text className="text-sm text-secondary-foreground">{MORE}</Text>
    </Pressable>
  )
}

/** A row a short swipe to the left slides aside to show its More button,
 * which opens the row's actions. A swipe only shows the button: it never
 * acts on the row itself. A swipe to the right, or the button, puts the row
 * back. While a screen reader runs, the button stands under the row instead,
 * where it can be reached without a swipe, and the row's own links and
 * buttons stay apart from it. */
export function RevealRow({ label, onMore, children }: { label: string; onMore: () => void; children: ReactNode }) {
  const reader = useScreenReader()
  const offset = useRef(new Animated.Value(0)).current
  const [open, setOpen] = useState(false)
  const [moved, setMoved] = useState(false)
  const resting = useRef(open)
  const responder = useMemo(() => {
    const rest = (next: boolean) => {
      resting.current = next
      setOpen(next)
      Animated.spring(offset, { toValue: next ? -REVEAL_PX : 0, useNativeDriver: false }).start(({ finished }) => {
        if (finished && !resting.current) setMoved(false)
      })
    }
    return {
      rest,
      handlers: PanResponder.create({
        onMoveShouldSetPanResponder: (_, { dx, dy }) => Math.abs(dx) > SWIPE_SLOP && Math.abs(dx) > 2 * Math.abs(dy),
        onPanResponderGrant: () => setMoved(true),
        onPanResponderMove: (_, { dx }) => offset.setValue(revealOffset(dx, resting.current)),
        onPanResponderRelease: (_, { dx }) => rest(revealedAfter(dx, resting.current)),
        onPanResponderTerminate: () => rest(resting.current),
      }).panHandlers,
    }
  }, [offset])
  if (reader) {
    return (
      <View className="gap-1">
        {children}
        <View className="items-end">
          <MoreButton label={label} onPress={onMore} />
        </View>
      </View>
    )
  }
  return (
    <View className="overflow-hidden">
      {moved && (
        <View collapsable={false} className="absolute inset-y-0 right-0 justify-center pl-2" style={{ width: REVEAL_PX }} importantForAccessibility={open ? "auto" : "no-hide-descendants"}>
          <MoreButton
            label={label}
            onPress={() => {
              responder.rest(false)
              onMore()
            }}
          />
        </View>
      )}
      <Animated.View testID="row-reveal" className="bg-background" style={{ transform: [{ translateX: offset }] }} {...responder.handlers}>
        {children}
      </Animated.View>
    </View>
  )
}
