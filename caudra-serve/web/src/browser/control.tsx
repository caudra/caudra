import { useId, type ComponentProps } from "react"
import { toast } from "sonner"

const UNAVAILABLE_TOAST = "browser-unavailable"

/** Says why a control cannot act, replacing the reason shown for an earlier press. */
export const sayUnavailable = (reason: string) => toast(reason, { id: UNAVAILABLE_TOAST })

/** A button that stays focusable while it cannot act, names the reason in its tooltip and
 * description, and says it again when pressed, so a touch user learns it too. */
export function Control({
  unavailable,
  className = "browser-button",
  title,
  onClick,
  children,
  ...props
}: ComponentProps<"button"> & { unavailable: string | null }) {
  const reason = useId()
  return (
    <>
      <button
        {...props}
        className={className}
        aria-disabled={unavailable ? true : undefined}
        aria-describedby={unavailable ? reason : undefined}
        title={unavailable ?? title}
        onClick={(event) => {
          if (!unavailable) return onClick?.(event)
          event.preventDefault()
          sayUnavailable(unavailable)
        }}
      >
        {children}
      </button>
      {unavailable && (
        <span id={reason} hidden>
          {unavailable}
        </span>
      )}
    </>
  )
}
