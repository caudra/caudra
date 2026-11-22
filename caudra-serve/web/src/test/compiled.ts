import { plugin } from "bun"
import { transformSync } from "@babel/core"
import { readFileSync } from "node:fs"

const COMPILED = "?compiled"

plugin({
  name: "react-compiler",
  setup(build) {
    build.onLoad({ filter: /\?compiled$/ }, ({ path }) => {
      const file = path.slice(0, -COMPILED.length)
      const built = transformSync(readFileSync(file, "utf8"), {
        filename: file,
        babelrc: false,
        configFile: false,
        parserOpts: { plugins: ["typescript", "jsx"] },
        plugins: ["babel-plugin-react-compiler"],
      })
      return { contents: built!.code!, loader: "tsx" }
    })
  },
})

/** The module at `path` as the React Compiler builds it for the app: a
 * module of its own, beside the plain one that other imports share. */
export const importCompiled = <T>(path: string): Promise<T> => import(`${path}${COMPILED}`) as Promise<T>
