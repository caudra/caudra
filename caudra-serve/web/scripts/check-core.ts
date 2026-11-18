import ts from "typescript"

import { checkDiagnostics, core, corePrograms, specifier, visit, webOnly } from "./core-program"

const browserTypes = /\/(?:typescript\/lib\/lib\.dom\.|(?:@types\/)?react-dom\/|@types\/bun\/|bun-types\/)/
// Of the web's direct CodeMirror dependencies, only state doesn't depend on view.
const browserPackage = /^(?:(?:react-dom|lucide-react|radix-ui|sonner)(?:\/|$)|@(?:xterm|radix-ui)\/|@codemirror\/(?:view|autocomplete|commands|lang-[^/]+|language(?:-data)?|lint|merge|search|theme-one-dark)(?:\/|$))/
// Expo supplies structuredClone; runtime/polyfills.ts supplies the array-by-copy methods
// and crypto's random methods, not the rest of Web Crypto.
const missingProperties = new Set(["Intl.Segmenter", "Crypto.subtle"])

// Pre-existing runtime cycles: the machine's mutually recursive transition helpers,
// and store slices that read back through the store barrel. Untangling these changes
// production modules. Pin individual edges, not just membership of the two SCCs.
const existingEdges: Record<string, string[]> = {
  "chat/machine/asks.ts": ["inbound", "prompts"],
  "chat/machine/inbound.ts": ["prompts"],
  "chat/machine/links.ts": ["asks", "loads", "prompts", "sockets"],
  "chat/machine/loads.ts": ["links", "sockets"],
  "chat/machine/prompts.ts": ["links", "loads"],
  "chat/machine/sockets.ts": ["links"],
  "intel/settings.ts": ["../store/index"],
  "store/browser.ts": ["projects"],
  "store/center.ts": ["projects", "sessions"],
  "store/index.ts": ["browser", "center", "intel", "projects", "sessions", "terminals"],
  "store/intel.ts": ["../intel/settings"],
  "store/projects.ts": ["index"],
  "store/sessions.ts": ["projects"],
  "store/terminals.ts": ["index", "projects"],
}

function erased(node: ts.Node) {
  if (ts.isImportTypeNode(node)) return true
  if (ts.isExportDeclaration(node)) return node.isTypeOnly ||
    (node.exportClause && ts.isNamedExports(node.exportClause) && node.exportClause.elements.length > 0 && node.exportClause.elements.every((e) => e.isTypeOnly))
  if (!ts.isImportDeclaration(node)) return false
  const clause = node.importClause
  const bindings = clause?.namedBindings
  return clause?.isTypeOnly || (!clause?.name && bindings && ts.isNamedImports(bindings) && bindings.elements.length > 0 && bindings.elements.every((e) => e.isTypeOnly))
}

/** Tarjan components, including one-node cycles. */
function cycles(graph: Map<string, Set<string>>): string[][] {
  const index = new Map<string, number>()
  const low = new Map<string, number>()
  const stack: string[] = []
  const active = new Set<string>()
  const result: string[][] = []
  function connect(file: string) {
    index.set(file, index.size)
    low.set(file, index.get(file)!)
    stack.push(file)
    active.add(file)
    for (const target of graph.get(file)!) {
      if (!index.has(target)) {
        connect(target)
        low.set(file, Math.min(low.get(file)!, low.get(target)!))
      } else if (active.has(target)) {
        low.set(file, Math.min(low.get(file)!, index.get(target)!))
      }
    }
    if (index.get(file) !== low.get(file)) return
    const component: string[] = []
    do {
      const member = stack.pop()!
      active.delete(member)
      component.push(member)
    } while (component.at(-1) !== file)
    if (component.length > 1 || graph.get(file)!.has(file)) result.push(component.sort())
  }
  for (const file of graph.keys()) if (!index.has(file)) connect(file)
  return result
}

for (const { program, files, platform } of corePrograms()) {
  const checker = program.getTypeChecker()
  const graph = new Map(files.map((file) => [file.fileName, new Set<string>()]))
  const errors: string[] = []
  for (const file of program.getSourceFiles()) {
    if (browserTypes.test(file.fileName)) errors.push(`Browser-only declaration: ${file.fileName}`)
    if (file.fileName.startsWith(`${webOnly}/`)) errors.push(`Web-only module in the shared core: ${file.fileName.slice(webOnly.length + 1)}`)
  }
  for (const file of files) {
    visit(file, (node) => {
      function report(message: string) {
        const { line } = file.getLineAndCharacterOfPosition(node.getStart(file))
        errors.push(`client/src/${file.fileName.slice(core.length + 1)}:${line + 1}: ${message}`)
      }
      const name = specifier(node)
      if (name) {
        if (browserPackage.test(name.text)) report(`browser-only import ${name.text}`)
        const target = checker.getSymbolAtLocation(name)?.declarations?.[0]?.getSourceFile().fileName
        if (target && graph.has(target) && !erased(node)) graph.get(file.fileName)!.add(target)
      }
      if (ts.isPropertyAccessExpression(node) || ts.isElementAccessExpression(node)) {
        const key = ts.isPropertyAccessExpression(node) ? node.name.text
          : ts.isStringLiteralLike(node.argumentExpression) ? node.argumentExpression.text : undefined
        if (key !== "Segmenter" && key !== "subtle") return
        const type = checker.getNonNullableType(checker.getTypeAtLocation(node.expression))
        const property = `${type.symbol?.name}.${key}`
        if (missingProperties.has(property)) report(`${property} is unavailable on Hermes`)
      }
    })
  }
  for (const group of cycles(graph)) {
    for (const source of group) {
      const file = source.slice(core.length + 1)
      const allowed = existingEdges[file]?.map((name) => ts.sys.resolvePath(`${source}/../${name}.ts`).replaceAll("\\", "/"))
      for (const target of graph.get(source)!) {
        if (group.includes(target) && !allowed?.includes(target)) errors.push(`new cyclic import: ${file} -> ${target.slice(core.length + 1)}`)
      }
    }
  }
  if (errors.length) throw new Error(`${platform}:\n${errors.join("\n")}`)
  checkDiagnostics(ts.getPreEmitDiagnostics(program))
  console.log(`${platform}: checked ${files.length} shared files without the DOM.`)
}
