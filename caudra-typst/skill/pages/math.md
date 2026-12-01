# Math cheat sheet

Typst math is not LaTeX. There are no backslash commands, grouping uses parentheses instead of braces, and functions take comma-separated arguments. The document below compiles and shows the common constructs; the comments give the LaTeX they replace.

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
#set page(paper: "a4", margin: 2cm)
#set text(font: "New Computer Modern", size: 11pt)
#set heading(numbering: "1.")
#set math.equation(numbering: "(1)")
#show heading: set block(above: 1.4em, below: 0.8em)

= Inline and display

The area of a circle is $A = pi r^2$ and Euler's identity reads
$e^(i pi) + 1 = 0$. A display equation has spaces inside the dollars:

$ E = m c^2 $ <eq:energy>

@eq:energy refers to the equation above.

= Fractions, roots, powers

$ frac(a, b) quad a/b quad (x + 1)/(x - 1) quad sqrt(x) quad root(3, x) quad x^(n+1) quad x_(i j) quad x_"max" $

= Big operators and limits

// \sum_{i=1}^{n} i = \frac{n(n+1)}{2}
$ sum_(i=1)^n i = (n(n + 1))/2 $
// \int_0^\infty e^{-x^2} dx = \frac{\sqrt\pi}{2}
$ integral_0^infinity e^(-x^2) dif x = sqrt(pi)/2 $
$ lim_(x -> 0) (sin x)/x = 1 quad product_(k=1)^n k = n! quad union.big_(i in I) A_i $

= Alignment and line breaks

// \begin{aligned} ... \end{aligned}
$ (a + b)^2 &= (a + b)(a + b) \
            &= a^2 + 2 a b + b^2 $

= Cases, matrices, vectors

// \begin{cases} ... \end{cases}
$ f(x) = cases(
  x^2 & "if" x >= 0,
  -x & "otherwise",
) $

// \begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}, \begin{bmatrix} ... \end{bmatrix}
$ A = mat(1, 2; 3, 4) quad B = mat(delim: "[", a, b; c, d) quad det(A) = mat(delim: "|", 1, 2; 3, 4) $

// column vector; for the arrow accent \vec{v} use arrow(v)
$ vec(x, y, z) quad arrow(v) dot arrow(w) = |arrow(v)| |arrow(w)| cos theta $

= Accents and styles

// \hat{x} \bar{x} \tilde{x} \dot{x} \overline{AB}
$ hat(x) quad macron(x) quad tilde(x) quad dot(x) quad overline(A B) quad underline(x) $
// \mathbf{v} \mathrm{d} \mathcal{L} \mathbb{R} \mathfrak{g}
$ bold(v) quad upright(d) quad cal(L) quad bb(R) = RR quad frak(g) quad NN subset ZZ subset QQ subset RR subset CC $

= Delimiters

// \left( \frac{a}{b} \right), \|x\|, |x|, \lfloor x \rfloor, \langle u, v \rangle
$ (a/b) quad lr([sum_i x_i], size: #150%) quad norm(x) quad abs(x) quad floor(x) quad ceil(x) quad chevron.l u, v chevron.r $

= Operators and text

// \operatorname{argmax}_\theta, \text{for all}
$ op("argmax", limits: #true)_theta cal(L)(theta) quad "rank"(A) = n "for all" A in cal(M) $
$ binom(n, k) = n! / (k! (n - k)!) quad f'(x) quad partial_x f quad nabla dot bold(F) $

= Symbols

$ alpha, beta, gamma, delta, epsilon, theta, lambda, mu, pi, sigma, phi, omega, Gamma, Delta, Sigma, Omega $
$ <= quad >= quad != quad approx quad equiv quad prop quad plus.minus quad times quad dot quad infinity $
$ -> quad => quad <=> quad |-> quad arrow.l quad arrow.t quad arrow.r.long quad arrow.r.squiggly $
$ in quad in.not quad subset.eq quad union quad inter quad emptyset quad forall quad exists quad not $
$ dots.h quad dots.c quad dots.v quad dots.down quad ell quad degree quad star quad ast $

= Spacing

// \, \; \quad \qquad
$ a thin b med c thick d quad e wide f $
```
