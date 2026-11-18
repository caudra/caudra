import type { LucideIcon } from "lucide-react-native"
import { useResolveClassNames } from "uniwind"

const SIZES = { sm: 16, md: 20, lg: 24 } as const
const FOREGROUND = "text-foreground"

export type IconProps = {
  icon: LucideIcon
  size?: keyof typeof SIZES
  className?: string
  testID?: string
}

export function Icon({ icon: Glyph, size = "md", className = FOREGROUND, testID }: IconProps) {
  const { color } = useResolveClassNames(className)
  return <Glyph size={SIZES[size]} color={color} accessible={false} accessibilityElementsHidden importantForAccessibility="no" testID={testID} />
}
