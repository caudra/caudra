import type { ComponentProps } from "react"
import { Button } from "#web/components/ui/button"
import { useInlineConfirm } from "./use-inline-confirm"

export function ConfirmButton({ label, confirmation, action, ...props }: Omit<ComponentProps<typeof Button>, "onClick" | "children"> & { label: string; confirmation: string; action: () => void }) {
  const { armed, ...confirm } = useInlineConfirm(action)
  return <Button {...props} {...confirm} className={`pointer-coarse:min-h-11 ${props.className ?? ""}`}>{armed ? confirmation : label}</Button>
}
