import ts from "typescript"

export const web = ts.sys.resolvePath(`${import.meta.dir}/..`).replaceAll("\\", "/")
export const core = `${web}/client/src`
export const webOnly = `${web}/src`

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

export function coreProgram() {
  const config = ts.readConfigFile(`${web}/tsconfig.core.json`, ts.sys.readFile)
  if (config.error) checkDiagnostics([config.error])
  const parsed = ts.parseJsonConfigFileContent(config.config, ts.sys, web)
  checkDiagnostics(parsed.errors)
  return ts.createProgram(parsed.fileNames, parsed.options)
}
