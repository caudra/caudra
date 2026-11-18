import ts from "typescript"

export const web = ts.sys.resolvePath(`${import.meta.dir}/..`).replaceAll("\\", "/")
const mobile = `${web}/../../caudra-mobile/src`
const extensions = [".ts", ".tsx"]

export function visit(node: ts.Node, inspect: (node: ts.Node) => void) {
  inspect(node)
  ts.forEachChild(node, (child) => visit(child, inspect))
}

/** Imports with a statically known target, including erased types and lazy chunks. */
export function specifier(node: ts.Node) {
  const literal = ts.isImportDeclaration(node) || ts.isExportDeclaration(node) ? node.moduleSpecifier
    : ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword ? node.arguments[0]
    : ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) ? node.argument.literal
    : undefined
  return literal && ts.isStringLiteralLike(literal) ? literal : undefined
}

export function checkDiagnostics(diagnostics: readonly ts.Diagnostic[]) {
  if (diagnostics.length) throw new Error(ts.formatDiagnostics(diagnostics, {
    getCanonicalFileName: (path) => path, getCurrentDirectory: () => web, getNewLine: () => "\n",
  }))
}

function mobileImports() {
  const aliases = new Map<string, string>()
  if (!ts.sys.directoryExists(mobile)) {
    console.warn("caudra-mobile/src absent: skipping mobile import discovery; still checking headless/.")
    return aliases
  }
  for (const path of ts.sys.readDirectory(mobile, extensions, ["dom"])) {
    const source = ts.createSourceFile(path, ts.sys.readFile(path)!, ts.ScriptTarget.Latest)
    visit(source, (node) => {
      const name = specifier(node)?.text
      if (name?.startsWith("@/")) aliases.set(name, path)
    })
  }
  return aliases
}

export function* corePrograms() {
  const headless = ts.sys.readDirectory(`${web}/src/headless`, extensions, ["**/*.test.ts", "**/*.test.tsx"])
  const config = ts.readConfigFile(`${web}/tsconfig.core.json`, ts.sys.readFile)
  if (config.error) checkDiagnostics([config.error])
  const parsed = ts.parseJsonConfigFileContent({ ...config.config, files: headless, include: [] }, ts.sys, web)
  checkDiagnostics(parsed.errors)
  const aliases = mobileImports()
  // Keep the two graphs separate: a path through Android and back through iOS isn't a cycle.
  for (const platform of ["android", "ios"]) {
    const options = { ...parsed.options, moduleSuffixes: [`.${platform}`, ".native", ""] }
    const roots = new Set(headless)
    for (const [name, importer] of aliases) {
      const target = ts.resolveModuleName(name, importer, options, ts.sys).resolvedModule
      if (!target) throw new Error(`${importer}: cannot resolve ${name} for ${platform}`)
      roots.add(target.resolvedFileName)
    }
    const program = ts.createProgram([...roots], options)
    const files = program.getSourceFiles().filter((file) => file.fileName.startsWith(`${web}/src/`))
    yield { platform, program, files }
  }
}
