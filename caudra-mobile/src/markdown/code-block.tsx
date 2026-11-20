import { useEffect, useMemo, useState } from "react"
import { ScrollView, Text, View } from "react-native"

import { useHighlighted } from "@/headless/highlighted"
import { DARK_SYNTAX, LIGHT_SYNTAX, type Palette } from "@/highlight/syntax"
import { SYNTAX_CLASSES, type Highlighted, type SyntaxClass } from "@/highlight/tokens"
import { useDark } from "~/dom/use-dark"
import { MONO } from "~/markdown/fonts"
import { copyText } from "~/ui/clipboard"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const COPY_CODE = "Copy code"
const COPIED_MS = 2000

const syntaxStyles = (palette: Palette) =>
  Object.fromEntries(SYNTAX_CLASSES.map((syntax) => [syntax, { color: palette[syntax] }])) as Record<SyntaxClass, { color: string }>
const LIGHT_STYLES = syntaxStyles(LIGHT_SYNTAX)
const DARK_STYLES = syntaxStyles(DARK_SYNTAX)

function Coloured({ highlighted, dark }: { highlighted: Highlighted; dark: boolean }) {
  const pieces = useMemo(() => highlighted.pieces(), [highlighted])
  const styles = dark ? DARK_STYLES : LIGHT_STYLES
  return pieces.map(([piece, syntax], index) =>
    syntax === null ? piece : (
      <Text key={index} style={styles[syntax]}>
        {piece}
      </Text>
    )
  )
}

/** A code block that keeps its lines, coloured in the language its fence names, and scrolls sideways. */
export function CodeBlock({ text, language = null }: { text: string; language?: string | null }) {
  const highlighted = useHighlighted(text, language)
  const dark = useDark()
  const [copied, setCopied] = useState(false)
  useEffect(() => {
    if (!copied) return
    const timer = setTimeout(() => setCopied(false), COPIED_MS)
    return () => clearTimeout(timer)
  }, [copied])
  return (
    <View className="flex-row items-start rounded-md bg-muted">
      <ScrollView horizontal className="flex-1" contentContainerClassName="p-2">
        <Text selectable style={MONO} className="text-sm text-foreground">
          {highlighted ? <Coloured highlighted={highlighted} dark={dark} /> : text}
        </Text>
      </ScrollView>
      <IconButton label={COPY_CODE} icon={copied ? icons.check : icons.copy} size="sm" onPress={() => void copyText(text).then(setCopied)} />
    </View>
  )
}
