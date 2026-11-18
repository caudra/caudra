import { useMemo } from "react"
import { ScrollView, Text } from "react-native"

import { useHighlighted } from "@/headless/highlighted"
import { DARK_SYNTAX, LIGHT_SYNTAX, type Palette } from "@/highlight/syntax"
import { SYNTAX_CLASSES, type Highlighted, type SyntaxClass } from "@/highlight/tokens"
import { useDark } from "~/dom/use-dark"
import { MONO } from "~/markdown/fonts"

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
  return (
    <ScrollView horizontal className="rounded-md bg-muted" contentContainerClassName="p-2">
      <Text selectable style={MONO} className="text-sm text-foreground">
        {highlighted ? <Coloured highlighted={highlighted} dark={dark} /> : text}
      </Text>
    </ScrollView>
  )
}
