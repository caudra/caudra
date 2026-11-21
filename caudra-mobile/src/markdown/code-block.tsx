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

export const COPY_CODE = "Copy code"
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

/** The numbers of the lines of `text`, the first `start`, one to a line. */
function lineNumbers(text: string, start: number): string {
  return Array.from({ length: text.split("\n").length }, (_, index) => start + index).join("\n")
}

/** A code block that keeps its lines, coloured in the language its fence
 * names, numbered from `startLine` where it is given, and scrolls sideways.
 * Its copy button copies `copy`, the whole of what it shows a page of. */
export function CodeBlock({ text, language = null, startLine, copy = text }: { text: string; language?: string | null; startLine?: number; copy?: string }) {
  const highlighted = useHighlighted(text, language)
  const dark = useDark()
  const [copied, setCopied] = useState(false)
  const numbers = useMemo(() => (startLine === undefined ? null : lineNumbers(text, startLine)), [text, startLine])
  useEffect(() => {
    if (!copied) return
    const timer = setTimeout(() => setCopied(false), COPIED_MS)
    return () => clearTimeout(timer)
  }, [copied])
  return (
    <View className="flex-row items-start rounded-md bg-muted">
      {numbers !== null && (
        <Text testID="code-line-numbers" style={MONO} className="py-2 pl-2 text-right text-sm text-muted-foreground">
          {numbers}
        </Text>
      )}
      <ScrollView horizontal className="flex-1" contentContainerClassName="p-2">
        <Text selectable style={MONO} className="text-sm text-foreground">
          {highlighted ? <Coloured highlighted={highlighted} dark={dark} /> : text}
        </Text>
      </ScrollView>
      <IconButton label={COPY_CODE} icon={copied ? icons.check : icons.copy} size="sm" onPress={() => void copyText(copy).then(setCopied)} />
    </View>
  )
}
