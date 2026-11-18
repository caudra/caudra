/** Jest runs modules as CommonJS with no hook for `import()`, so a lazily loaded module is required
 * on the next tick instead, as a release bundle loads it. */
module.exports = function dynamicImportAsRequire({ template }) {
  const load = template.expression("Promise.resolve().then(() => require(SPECIFIER))")
  return {
    visitor: {
      CallExpression(call) {
        if (call.node.callee.type === "Import") call.replaceWith(load({ SPECIFIER: call.node.arguments[0] }))
      },
    },
  }
}
