declare module "@ironcalc/wasm/wasm.js?engine" {
  import type * as Glue from "@ironcalc/wasm"

  /** IronCalc's glue run anew, which its `default` starts on a wasm instance of its own. */
  export function engine(): typeof Glue
}
