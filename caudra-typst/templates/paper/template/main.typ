// Edit the values in `data`, then write the paper after the layout. The layout sets the title
// block and the abstract across both columns from these values.
#let data = (
  title: [Sparse Attention with Learned Routing for Long Documents],
  authors: (
    (name: "Ana Ribeiro", affiliation: "University of Porto", email: "ana@example.edu"),
    (name: "Tomás Varga", affiliation: "ETH Zürich", email: "tvarga@example.edu"),
  ),
  abstract: [
    Attention over long documents costs time quadratic in their length. We route
    each query to a small set of key blocks chosen by a learned scorer, which keeps
    cost linear while matching dense attention on three long-document benchmarks.
    Routing adds 2 % parameters and trains end to end.
  ],
  paper: "us-letter",
)

// Layout
#let paper(data, body) = {
  set document(title: data.title, author: data.authors.map(a => a.name))
  set page(paper: data.paper, margin: (x: 1.9cm, y: 2.3cm), columns: 2, numbering: "1")
  set columns(gutter: 0.8cm)
  set text(font: "New Computer Modern", size: 10pt, lang: "en")
  set par(justify: true, leading: 0.55em, spacing: 0.65em, first-line-indent: 1em)
  set heading(numbering: "1.1")
  set math.equation(numbering: "(1)")
  show heading: set text(size: 10.5pt)
  show heading: set block(above: 1.3em, below: 0.8em)
  show figure.caption: set text(size: 9pt)
  show figure.where(kind: table): set figure.caption(position: top)

  place(top + center, float: true, scope: "parent", clearance: 1.6em)[
    #align(center)[
      #text(size: 17pt, weight: "bold", hyphenate: false, data.title)
      #v(0.8em)
      #grid(
        columns: (auto,) * data.authors.len(),
        column-gutter: 2.5em,
        ..data.authors.map(a => [
          #a.name \
          #text(size: 9pt, a.affiliation) \
          #text(size: 9pt, raw(a.email))
        ]),
      )
    ]
    #v(0.6em)
    #pad(x: 1.5cm)[
      #set par(first-line-indent: 0pt)
      #set text(size: 9pt)
      *Abstract.* #data.abstract
    ]
  ]
  body
}

#show: paper.with(data)

= Introduction

Transformers compare every token with every other token, so their cost grows
with the square of the input length @vaswani2017. Long documents such as
contracts and scientific articles exceed common context limits. Sparse
patterns reduce this cost but fix in advance which tokens may interact.
We instead learn the pattern from data.

= Method

== Block routing

We split the keys into $B$ blocks of size $b$. For a query $q$, a scorer gives
each block $j$ the probability

$ p_j = exp(q^top macron(k)_j) / (sum_(i=1)^B exp(q^top macron(k)_i)) $ <eq:route>

where $macron(k)_j$ is the mean key of block $j$. The query attends only to the
$r$ blocks with the highest $p_j$, so its cost is $O(r b)$ instead of $O(B b)$.

== Training

@eq:route is not differentiable through the top-$r$ choice, so we add
an auxiliary loss that keeps the routing probabilities close to the attention
mass each block actually receives:

$ cal(L) = cal(L)_"task" + lambda sum_(j=1)^B (p_j - a_j)^2 $ <eq:loss>

with $lambda = 0.1$ in all experiments. @eq:loss adds no inference cost.

#figure(
  placement: top,
  rect(width: 100%, height: 3cm, fill: luma(235), stroke: 0.5pt + luma(160))[
    #align(center + horizon, text(size: 9pt, fill: luma(100))[routing diagram])
  ],
  caption: [Each query scores the key blocks and attends to the top $r$.],
) <fig:routing>

= Experiments

@tab:results compares routing with dense attention and a fixed sliding
window. @fig:routing shows the routing step.

#figure(
  table(
    columns: 4,
    align: (left, right, right, right),
    stroke: none,
    table.hline(stroke: 0.6pt),
    table.header([Model], [F1], [Memory], [Speed]),
    table.hline(stroke: 0.4pt),
    [Dense], [71.2], [1.00], [1.0×],
    [Window], [66.8], [0.21], [3.9×],
    [Routing], [*71.0*], [0.24], [3.4×],
    table.hline(stroke: 0.6pt),
  ),
  caption: [Results on long-document QA. Memory is relative to dense attention.],
) <tab:results>

Routing keeps the accuracy of dense attention at a quarter of its memory.

= Conclusion

Learned routing makes attention over long documents affordable without fixing
the sparsity pattern by hand.

// The entry lives in the document so the paper compiles on its own. In a real project, keep the
// entries in `refs.bib` and write `#bibliography("refs.bib", title: [References], style: "ieee")`.
#bibliography(
  bytes(
    "@inproceedings{vaswani2017,
      title = {Attention Is All You Need},
      author = {Vaswani, Ashish and Shazeer, Noam and Parmar, Niki and others},
      booktitle = {Advances in Neural Information Processing Systems},
      year = {2017},
    }",
  ),
  title: [References],
  style: "ieee",
)
