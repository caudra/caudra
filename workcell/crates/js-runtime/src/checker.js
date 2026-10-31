(lib) => {
  "use strict";
  const sync = globalThis.__sync;
  const LIB = "/lib.d.ts";
  const DECLARATIONS = "/declarations.d.ts";
  const SNIPPET = "/snippet.ts";
  // Matches the wrapper the guest runs a script in, so `await` and `return` mean the same here.
  const PREFIX = "(async () => {\n";
  const SUFFIX = "\n})();\n";
  const PREFIX_LINES = 1;
  const CATEGORIES = {
    [ts.DiagnosticCategory.Warning]: "warning",
    [ts.DiagnosticCategory.Error]: "error",
    [ts.DiagnosticCategory.Suggestion]: "suggestion",
    [ts.DiagnosticCategory.Message]: "message",
  };
  const target = ts.ScriptTarget.ES2022;
  const module = ts.ModuleKind.ESNext;
  // Host replies are untyped JSON, so callbacks over them and `catch` bindings stay `any`
  // rather than refusing the snippets models write most.
  const options = {
    strict: true,
    noImplicitAny: false,
    useUnknownInCatchVariables: false,
    noLib: true,
    target,
    module,
    types: [],
    sourceMap: true,
  };
  const files = new Map([
    [LIB, lib],
    [DECLARATIONS, ""],
    [SNIPPET, PREFIX + SUFFIX],
  ]);
  const versions = new Map([...files.keys()].map((name) => [name, 0]));
  const service = ts.createLanguageService({
    getCompilationSettings: () => options,
    getScriptFileNames: () => [...files.keys()],
    getScriptVersion: (name) => String(versions.get(name) ?? 0),
    getScriptSnapshot: (name) =>
      files.has(name) ? ts.ScriptSnapshot.fromString(files.get(name)) : undefined,
    getCurrentDirectory: () => "/",
    getDefaultLibFileName: () => LIB,
    fileExists: (name) => files.has(name),
    readFile: (name) => files.get(name),
    readDirectory: () => [],
    useCaseSensitiveFileNames: () => true,
    getNewLine: () => "\n",
  });

  const update = (name, text) => {
    files.set(name, text);
    versions.set(name, versions.get(name) + 1);
  };

  // Lines and columns are 1-based, and columns count Unicode code points.
  const column = (file, offset) => {
    const lineStart = file.getPositionOfLineAndCharacter(
      file.getLineAndCharacterOfPosition(offset).line,
      0,
    );
    return [...file.text.slice(lineStart, offset)].length + 1;
  };
  const inFile = (file, offset) => ({
    line: file.getLineAndCharacterOfPosition(offset).line + 1,
    column: column(file, offset),
  });
  // Positions inside the wrapper clamp to the nearest end of the user's text.
  const inSnippet = (snippet) => {
    const lines = snippet.split("\n").length;
    return (file, offset) => {
      const line = file.getLineAndCharacterOfPosition(offset).line + 1 - PREFIX_LINES;
      if (line < 1) return { line: 1, column: 1 };
      if (line <= lines) return { line, column: column(file, offset) };
      const lastLine = file.getPositionOfLineAndCharacter(lines - 1 + PREFIX_LINES, 0);
      return { line: lines, column: column(file, file.getLineEndOfPosition(lastLine)) };
    };
  };

  // Every call of a name or a method as [name, line, column, end line, end column] in the
  // snippet, outer calls before the calls in their arguments.
  const calls = (locate, file) => {
    const found = [];
    const callee = (expression) =>
      ts.isIdentifier(expression)
        ? expression.text
        : ts.isPropertyAccessExpression(expression)
          ? expression.name.text
          : undefined;
    const visit = (node) => {
      const name = ts.isCallExpression(node) ? callee(node.expression) : undefined;
      if (name !== undefined) {
        const start = locate(file, node.getStart(file));
        const end = locate(file, node.end);
        found.push([name, start.line, start.column, end.line, end.column]);
      }
      ts.forEachChild(node, visit);
    };
    visit(file);
    return found;
  };

  // `marks` holds every mapped position of the emitted JavaScript as [line, column, snippet
  // line, snippet column], all 1-based in code points, in emitted order.
  const sourceMap = (snippet, file, javascript, map) => {
    const locate = inSnippet(snippet);
    const emitted = ts.computeLineStarts(javascript);
    const marks = [];
    const decoder = ts.decodeMappings(JSON.parse(map).mappings);
    for (let next = decoder.next(); !next.done; next = decoder.next()) {
      const mark = next.value;
      if (mark.sourceLine === undefined) continue;
      const start = emitted[mark.generatedLine];
      const column = [...javascript.slice(start, start + mark.generatedCharacter)].length + 1;
      const offset = file.getPositionOfLineAndCharacter(mark.sourceLine, mark.sourceCharacter);
      const original = locate(file, offset);
      marks.push([mark.generatedLine + 1, column, original.line, original.column]);
    }
    return { marks, calls: calls(locate, file) };
  };
  const MAP_COMMENT = /\/\/# sourceMappingURL=[^\n]*\n?$/;

  const describe = (locate) => (diagnostic) => ({
    code: diagnostic.code,
    category: CATEGORIES[diagnostic.category],
    message: ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n"),
    location:
      diagnostic.file && diagnostic.start !== undefined
        ? locate(diagnostic.file, diagnostic.start)
        : undefined,
  });
  const failed = (diagnostics) => diagnostics.some((diagnostic) => diagnostic.category === "error");

  const check = (snippet) => {
    update(SNIPPET, PREFIX + snippet + SUFFIX);
    return [
      ...service.getSyntacticDiagnostics(SNIPPET),
      ...service.getSemanticDiagnostics(SNIPPET),
    ].map(describe(inSnippet(snippet)));
  };

  // Emits the prologue ("use strict" under `strict`) and the wrapper's statements, so the output
  // runs as the body of the guest's own async wrapper.
  const unwrap = (context) => (file) => {
    const prologue = file.statements.filter(ts.isPrologueDirective);
    const [wrapper, ...rest] = file.statements.slice(prologue.length);
    const body = wrapper?.expression?.expression?.expression?.body;
    if (rest.length > 0 || !body || !ts.isBlock(body)) {
      throw new Error("the snippet closes the async function it runs in");
    }
    return context.factory.updateSourceFile(file, [...prologue, ...body.statements]);
  };

  // Reuses the program, and so the type information, that `check` just built.
  const emit = (snippet) => {
    const program = service.getProgram();
    const file = program.getSourceFile(SNIPPET);
    let javascript;
    let map;
    const write = (name, text) => {
      if (name.endsWith(".map")) map = text;
      else javascript = text.replace(MAP_COMMENT, "");
    };
    program.emit(file, write, undefined, false, { after: [unwrap] });
    return { javascript, sourceMap: sourceMap(snippet, file, javascript, map) };
  };

  const strip = (snippet) => {
    const text = PREFIX + snippet + SUFFIX;
    const output = ts.transpileModule(text, {
      compilerOptions: options,
      fileName: SNIPPET,
      reportDiagnostics: true,
      transformers: { after: [unwrap] },
    });
    const diagnostics = output.diagnostics.map(describe(inSnippet(snippet)));
    if (failed(diagnostics)) return { diagnostics };
    const javascript = output.outputText.replace(MAP_COMMENT, "");
    const file = ts.createSourceFile(SNIPPET, text, target);
    return { diagnostics, javascript, sourceMap: sourceMap(snippet, file, javascript, output.sourceMapText) };
  };

  const checker = {
    prepare: (declarations) => {
      update(DECLARATIONS, declarations);
      const program = service.getProgram();
      const diagnostics = [
        ...program.getOptionsDiagnostics(),
        ...program.getGlobalDiagnostics(),
        ...service.getSyntacticDiagnostics(DECLARATIONS),
        ...service.getSemanticDiagnostics(DECLARATIONS),
      ].map(describe(inFile));
      return diagnostics;
    },
    check,
    strip,
    checkAndStrip: (snippet) => {
      const diagnostics = check(snippet);
      if (failed(diagnostics)) return { diagnostics };
      sync("phase", "[]");
      return { diagnostics, ...emit(snippet) };
    },
  };
  check("");
  Object.defineProperty(globalThis, "__checker", { value: Object.freeze(checker) });
  return (json) => JSON.parse(json);
}
