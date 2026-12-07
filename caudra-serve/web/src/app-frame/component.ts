import type { ComponentType } from "react"

/** A component, as React renders one: a function or class, or what `memo`, `forwardRef` and
 * `lazy` return. */
export function isComponent(value: unknown): value is ComponentType {
  return typeof value === "function" || (typeof value === "object" && value !== null && "$$typeof" in value)
}
