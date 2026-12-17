import type { LucideIcon } from "lucide-react-native"
import { useResolveClassNames } from "uniwind"

const SIZES = { badge: 12, sm: 16, md: 20, lg: 24 } as const
const FOREGROUND = "text-foreground"

export type IconProps = {
  icon: LucideIcon
  size?: keyof typeof SIZES
  className?: string
  /** A colour from outside the theme, such as a native header's tint, in place of `className`'s. */
  tint?: string
  testID?: string
}

export function Icon({ icon: Glyph, size = "md", className = FOREGROUND, tint, testID }: IconProps) {
  const { color } = useResolveClassNames(className)
  return <Glyph size={SIZES[size]} strokeWidth={size === "badge" ? 3 : 2} color={tint ?? color} accessible={false} accessibilityElementsHidden importantForAccessibility="no" testID={testID} />
}
