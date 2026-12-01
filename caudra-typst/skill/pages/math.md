# Math cheat sheet

Typst math is not LaTeX. There are no backslash commands, grouping uses parentheses instead of braces, and functions take comma-separated arguments.

The `math` template is a document that shows every common construct with the LaTeX it replaces in a comment. Write it into the project and read it for the full list:

```js
await typst.new("math-sheet.typ", { template: "math" });
```

Rules to remember:

- `$x$` is inline. `$ x $`, with a space or newline after the opening and before the closing `$`, is a display equation.
- A single letter is a variable. A run of letters is a name: `pi`, `alpha`, `sin`, `sum`, `RR`. `$ab$` is an error (`unknown variable: ab`); write `$a b$` for a product.
- Quoted text is upright text: `"if"`, `"rank"`. Use it for words and multi-letter subscripts such as `x_"max"`.
- `^` and `_` attach the next item. Group with parentheses: `x^(2n)`, `sum_(i=1)^n`. The parentheses disappear. Braces stay visible.
- `a/b` makes a fraction. `(a+b)/c` puts the whole group on top. Write `a slash b` for a literal slash.
- `\` ends a line, `&` marks alignment points.
- Call functions with `#` to use code: `$#calc.pow(2, 10)$` or `$x = #value$`.
- Brackets grow automatically around tall content. `lr(...)` forces it.
- Numbered equations: `#set math.equation(numbering: "(1)")`, then put a label after the equation and refer to it with `@label`.

```typ
#set math.equation(numbering: "(1)")

$ sum_(i=1)^n i = (n(n + 1))/2 $ <eq:sum>
$ f(x) = cases(x^2 & "if" x >= 0, -x & "otherwise") quad A = mat(1, 2; 3, 4) quad vec(x, y) $
$ hat(x) quad macron(x) quad arrow(v) quad bb(R) quad cal(L) quad norm(x) quad chevron.l u, v chevron.r $
$ op("argmax", limits: #true)_theta cal(L)(theta) quad lim_(x -> 0) (sin x)/x = 1 $

@eq:sum is Gauss's sum.
```
