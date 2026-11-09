import { memo, useEffect, useState, type CSSProperties } from "react"
import type { ThemedTokenWithVariants } from "shiki"

import { clipText } from "@/chat/budget"
import { More } from "@/chat/show-more"
import { Button } from "@/components/ui/button"
import { copyText } from "@/lib/clipboard"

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
  const [copied, setCopied] = useState(false)
  const [tokens, setTokens] = useState<{ text: string; lines: ThemedTokenWithVariants[][] } | null>(
    null
  )
  const { shown, hidden, uncounted } = clipText(text, pages)
  useEffect(() => {
    let current = true
    void import("@/chat/highlight")
      .then((module) => module.highlight(shown, language))
      .then((lines) => {
        if (current) setTokens({ text: shown, lines })
      })
      .catch(() => {
        if (current) setTokens(null)
      })
    return () => {
      current = false
    }
  }, [shown, language])
  const lines =
    tokens?.text === shown
      ? tokens.lines
      : shown
          .split("\n")
          .map((content) => [{ content, offset: 0, variants: {} } as ThemedTokenWithVariants])
  return (
    <div className="min-w-0 overflow-hidden rounded-md border bg-muted/30" data-testid="code-block">
      <div className="flex items-center gap-2 border-b px-2 text-xs text-muted-foreground">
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
          onClick={() => {
            void copyText(text).then(
              () => setCopied(true),
              () => setCopied(false)
            )
          }}
        >
          {copied ? "Copied" : "Copy"}
        </Button>
      </div>
      <pre
        className={`max-h-96 overflow-auto p-2 font-mono text-xs leading-5 ${wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre"}`}
      >
        <code>
          {lines.map((line, index) => (
            <span className="block min-h-5" key={index}>
              {startLine !== undefined && (
                <span
                  className="mr-4 inline-block w-8 select-none text-right text-muted-foreground"
                  aria-hidden
                >
                  {startLine + index}
                </span>
              )}
              {line.map((token, part) => (
                <span
                  key={part}
                  className="code-token"
                  style={
                    {
                      color: token.variants.light?.color,
                      "--code-dark": token.variants.dark?.color
                    } as CSSProperties
                  }
                >
                  {token.content}
                </span>
              ))}
            </span>
          ))}
        </code>
      </pre>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
})
