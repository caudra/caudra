import { CheckIcon } from "lucide-react"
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

const loadHighlight = () => import("#web/chat/highlight")

const CodeLine = memo(function CodeLine({ line, number }: { line: ThemedTokenWithVariants[]; number?: number }) {
  return (
    <span className="block min-h-5" {...{ [COPY_LINE]: true }}>
      {number !== undefined && <span className="mr-4 inline-block w-8 select-none text-right text-muted-foreground" aria-hidden>{number}</span>}
      {line.map((token, part) => (
        <span key={part} className="code-token" style={{ color: token.variants.light?.color, "--code-dark": token.variants.dark?.color } as CSSProperties}>
          {token.content}
        </span>
      ))}
    </span>
  )
})

export const CodeBlock = memo(function CodeBlock({
  text,
  language = "text",
  startLine
}: {
  text: string
  language?: string
  startLine?: number
}) {
  const [pages, setPages] = useState(1)
  const [wrap, setWrap] = useState(false)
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
  const plain = useMemo(() => shown.split("\n").map((content) => [{ content, offset: 0, variants: {} } as ThemedTokenWithVariants]), [shown])
  const previous = tokens?.language === language && shown.startsWith(tokens.text) ? tokens : null
  const lines = previous?.text === shown
    ? previous.lines
    : plain.map((line, index) => previous && index < previous.lines.length - 1 ? previous.lines[index]! : line)
  return (
    <div ref={ref} className={cn("min-w-0 overflow-hidden rounded-md bg-muted/30", !framed && "border")} data-testid="code-block" data-language={language} data-framed-by-parent={framed || undefined}>
      <div className={cn("flex items-center gap-2 px-2 text-xs text-muted-foreground", !framed && "border-b")} {...{ [COPY_SKIP]: true }}>
        <span className="mr-auto font-mono">
          {language}
          {startLine !== undefined && ` · lines ${startLine}–${startLine + lines.length - 1}`}
        </span>
        <Button variant="ghost" size="sm" aria-pressed={wrap} onClick={() => setWrap(!wrap)}>
          Wrap
        </Button>
        <Button
          variant="ghost"
          size="sm"
          title={copied.said ?? undefined}
          aria-label={copied.said ?? undefined}
          onClick={() => void copied.copy(text, "Code", true)}
        >
          {copied.said ? <><CheckIcon />Copied</> : "Copy"}
        </Button>
      </div>
      <pre
        {...scroller}
        className={`max-h-96 overflow-auto p-2 font-mono text-xs leading-5 ${wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre"}`}
      >
        <code>
          {lines.map((line, index) => (
            <CodeLine key={index} line={line} number={startLine === undefined ? undefined : startLine + index} />
          ))}
        </code>
      </pre>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
})
