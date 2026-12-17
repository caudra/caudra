import { CheckIcon, CopyIcon, IndentIncreaseIcon, WrapTextIcon } from "lucide-react"
import { memo, useContext, useEffect, useLayoutEffect, useMemo, useState, type CSSProperties } from "react"
import type { ThemedTokenWithVariants } from "shiki"

import { clipText } from "@/chat/budget"
import { More } from "#web/chat/show-more"
import { Button } from "#web/components/ui/button"
import { useCopied } from "#web/hooks/use-copied"
import { FollowOutput } from "#web/chat/follow-output"
import { useStickToEnd } from "#web/chat/following-window"
import { useHighlightNear } from "#web/chat/highlight-near"
import { Streaming } from "@/chat/streaming"
import type { incrementalHighlight } from "#web/chat/highlight"
import { useNestingDepth } from "#web/chat/tools/nesting"
import { COPY_LINE, COPY_SKIP } from "#web/chat/selection-markdown"
import { cn } from "#web/lib/utils"
import { numberedLines } from "#web/chat/numbered-lines"
import { COMMAND_LANGUAGE, PLAIN } from "@/chat/tools/output"
import { useWordWrap } from "#web/workbench/word-wrap-setting"

export const WRAP_LINES = "Wrap lines"
export const FORMAT_COMMAND = "Format command"
export const COPY_CODE = "Copy code"
/** Languages that need no name over their code, and shorter names for some. */
const UNNAMED = new Set([PLAIN, "plaintext", "txt"])
const LANGUAGE_NAMES: Record<string, string> = { [COMMAND_LANGUAGE]: "shell" }
/** Where a mouse points, the header's buttons show on hover or focus, and stay while they say something. */
export const ON_HOVER =
  "transition-opacity motion-reduce:transition-none pointer-fine:opacity-0 group-hover/code:opacity-100 group-focus-within/code:opacity-100 aria-pressed:opacity-100 data-copied:opacity-100"

/** Buttons that sit over the code's first line where a mouse points keep it legible beneath them. */
export const OVER_CODE = "pointer-fine:bg-background/80 pointer-fine:backdrop-blur-sm"

const loadHighlight = () => import("#web/chat/highlight")

export interface Toggle {
  on: boolean
  set: (next: boolean) => void
}

const plainToken = (content: string) => ({ content, offset: 0, variants: {} }) as ThemedTokenWithVariants

/** `text` as lines of tokens, keeping every colour `highlighted` gave the text it
 * starts with, so a growing block only ever gains colour while the highlighter
 * catches up: what arrived since shows plain at the end of the line it joins. */
export function grownLines(highlighted: { text: string; lines: ThemedTokenWithVariants[][] } | null, text: string): ThemedTokenWithVariants[][] {
  if (highlighted?.text === text) return highlighted.lines
  const kept = highlighted !== null && text.startsWith(highlighted.text) ? highlighted.lines : []
  return text.split("\n").map((content, index) => {
    const line = kept[index]
    if (line === undefined) return [plainToken(content)]
    if (index < kept.length - 1) return line
    const tail = content.slice(line.reduce((length, token) => length + token.content.length, 0))
    return tail === "" ? line : [...line, plainToken(tail)]
  })
}

const CodeLine = memo(function CodeLine({ line }: { line: ThemedTokenWithVariants[] }) {
  return (
    <span className="block min-h-5" {...{ [COPY_LINE]: true }}>
      <span>
        {line.map((token, part) => (
          <span key={part} className="code-token" style={{ color: token.variants.light?.color, "--code-dark": token.variants.dark?.color } as CSSProperties}>
            {token.content}
          </span>
        ))}
      </span>
    </span>
  )
})

export const CodeBlock = memo(function CodeBlock({
  text,
  language = PLAIN,
  startLine,
  numbered = false,
  copy = text,
  format
}: {
  text: string
  language?: string
  startLine?: number
  /** Numbers the lines from 1 where there is more than one, as `startLine` always does from itself. */
  numbered?: boolean
  /** What the copy button copies, when that is not the text shown. */
  copy?: string
  /** The switch between a laid out command and the command as written, where there is one. */
  format?: Toggle
}) {
  const [pages, setPages] = useState(1)
  const [wrap, setWrap] = useWordWrap()
  const copied = useCopied()
  const streaming = useContext(Streaming)
  const follow = useContext(FollowOutput)
  const framed = useNestingDepth() > 0
  const { ref, near } = useHighlightNear()
  const worker = useMemo<{ promise?: ReturnType<typeof incrementalHighlight> }>(() => ({}), [language])
  const [tokens, setTokens] = useState<{ text: string; language: string; lines: ThemedTokenWithVariants[][] } | null>(
    null
  )
  const { shown, hidden, uncounted } = clipText(text, pages)
  const scroller = useStickToEnd<HTMLPreElement>(shown, streaming)
  useEffect(() => {
    if (!near) return
    let current = true
    void loadHighlight()
      .then(async (module) => {
        if (!current) return null
        if (!streaming) return module.highlight(shown, language)
        if (!worker.promise) worker.promise = module.incrementalHighlight(language)
        return (await worker.promise).append(shown, () => current)
      })
      .then((lines) => {
        if (current && lines) setTokens({ text: shown, language, lines })
      })
      .catch(() => {
        if (current) setTokens(null)
      })
    return () => {
      current = false
    }
  }, [shown, language, near, streaming, worker])
  useLayoutEffect(follow, [follow, tokens, wrap, pages])
  const lines = useMemo(() => grownLines(tokens?.language === language ? tokens : null, shown), [tokens, language, shown])
  const numbers = startLine !== undefined ? numberedLines(startLine, lines.length) : numbered && lines.length > 1 ? numberedLines(1, lines.length) : null
  const name = UNNAMED.has(language) ? null : (LANGUAGE_NAMES[language] ?? language)
  return (
    <div ref={ref} className={cn("group/code relative min-w-0 overflow-hidden rounded-md bg-muted/30", !framed && "border")} data-testid="code-block" data-language={language} data-framed-by-parent={framed || undefined}>
      <div className="flex items-center justify-end gap-1 px-1 pointer-fine:absolute pointer-fine:top-1 pointer-fine:right-1 pointer-fine:z-10 pointer-fine:px-0" {...{ [COPY_SKIP]: true }}>
        {name && <span className="mr-auto rounded-sm bg-muted/80 px-1.5 py-0.5 font-mono text-[0.625rem] leading-none text-muted-foreground pointer-fine:mr-0" data-testid="code-language">{name}</span>}
        {format && (
          <Button variant="ghost" size="icon-sm" className={cn(ON_HOVER, OVER_CODE)} aria-label={FORMAT_COMMAND} title={FORMAT_COMMAND} aria-pressed={format.on} data-testid="code-block-format" onClick={() => format.set(!format.on)}>
            <IndentIncreaseIcon aria-hidden />
          </Button>
        )}
        <Button variant="ghost" size="icon-sm" className={cn(ON_HOVER, OVER_CODE)} aria-label={WRAP_LINES} title={WRAP_LINES} aria-pressed={wrap} onClick={() => setWrap(!wrap)}>
          <WrapTextIcon aria-hidden />
        </Button>
        <Button
          variant="ghost"
          size="icon-sm"
          className={cn(ON_HOVER, OVER_CODE)}
          title={copied.said ?? COPY_CODE}
          aria-label={copied.said ?? COPY_CODE}
          data-copied={copied.said !== null || undefined}
          onClick={() => void copied.copy(copy, "Code", true)}
        >
          {copied.said ? <CheckIcon key="copied" aria-hidden className="animate-in zoom-in-75 duration-200 motion-reduce:animate-none" /> : <CopyIcon aria-hidden />}
        </Button>
      </div>
      <pre
        {...scroller}
        className={`max-h-96 overflow-auto p-2 font-mono text-xs leading-5 ${wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre"}`}
      >
        <code className={numbers?.className} style={numbers?.style}>
          {lines.map((line, index) => (
            <CodeLine key={index} line={line} />
          ))}
        </code>
      </pre>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
})
