import type { ReactNode } from "react"
import { cn } from "cn"
import { CheckIcon, CopyIcon, type LucideIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { useCopied } from "#web/hooks/use-copied"

const BOX_TONES = {
  muted: { box: "bg-muted/40", icon: "text-muted-foreground" },
  ok: { box: "border-emerald-500/30 bg-emerald-500/5", icon: "text-emerald-600 dark:text-emerald-400" },
} as const

/** A tinted box led by an icon, holding a value and the buttons that act on it. */
export function ValueBox({ icon: Icon, tone = "muted", className, children }: { icon: LucideIcon; tone?: keyof typeof BOX_TONES; className?: string; children: ReactNode }) {
  return (
    <div className={cn("flex items-center gap-2 rounded-lg border px-2.5 py-1.5 transition-colors duration-300", BOX_TONES[tone].box, className)}>
      <Icon aria-hidden className={cn("size-3.5 shrink-0", BOX_TONES[tone].icon)} />
      {children}
    </div>
  )
}

/** An icon button that copies `text`, and turns into a check once it has. */
export function CopyButton({ text, what, label, testId }: { text: string; what: string; label: string; testId?: string }) {
  const copied = useCopied()
  return (
    <Button
      size="icon-xs"
      variant="ghost"
      className="shrink-0 pointer-coarse:size-11"
      aria-label={copied.said ?? label}
      title={copied.said ?? label}
      onClick={() => void copied.copy(text, what)}
      data-testid={testId}
    >
      {copied.said ? <CheckIcon key="copied" className="animate-in zoom-in-75 duration-200 motion-reduce:animate-none" /> : <CopyIcon />}
    </Button>
  )
}

/** A value to copy, such as a link, a command, or a secret, in a tinted box with its copy button. */
export function CopyValue({ value, what, label, icon, testId, copyTestId }: { value: string; what: string; label: string; icon: LucideIcon; testId?: string; copyTestId?: string }) {
  return (
    <ValueBox icon={icon}>
      <code className="min-w-0 flex-1 font-mono text-xs break-all" data-testid={testId}>{value}</code>
      <CopyButton text={value} what={what} label={label} testId={copyTestId} />
    </ValueBox>
  )
}
