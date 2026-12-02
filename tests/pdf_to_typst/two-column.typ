#set document(title: [Cooling Load Estimates for Small Cold Stores])
#set page(paper: "a4", margin: (x: 1.8cm, y: 2.2cm), columns: 2, numbering: "1")
#set columns(gutter: 0.7cm)
#set text(font: "New Computer Modern", size: 10pt, lang: "en")
#set par(justify: true, leading: 0.55em, spacing: 0.7em, first-line-indent: 1em)
#set heading(numbering: "1.")
#set math.equation(numbering: "(1)")
#show heading: set text(size: 11pt)
#show heading: set block(above: 1.2em, below: 0.7em)

#place(top + center, float: true, scope: "parent", clearance: 1.5em)[
  #align(center)[
    #text(size: 16pt, weight: "bold")[Cooling Load Estimates for Small Cold Stores]
    #v(0.6em)
    Mira Okafor and Jonas Lindqvist \
    #text(size: 9pt)[Northwind Cooperative, Field Report 7]
    #v(0.8em)
    #block(width: 85%)[
      #set par(first-line-indent: 0pt)
      #text(size: 9pt)[*Abstract.* We compare three ways to estimate the cooling load of a
      store that holds up to 120 tonnes of produce. A simple heat balance, corrected for door
      openings, comes within 8 % of the load we measured over one harvest season.]
    ]
  ]
]

= Introduction

A cold store must remove the heat that comes in through its walls, the heat that the produce
gives off as it respires, and the heat that warm air brings in each time a door opens. Suppliers
size the cooling plant from an estimate of these loads, and an estimate that is too low leaves
produce warm on the busiest days of the harvest.

We built a store of 120 tonnes in 2025 and logged its power and temperatures every minute for
fourteen weeks. This report compares the measured load with three estimates made before the
store was built.

= Heat balance

The load through the walls follows from the area $A$, the heat transfer coefficient $U$ and the
difference between outside and inside temperature:

$ Q_"wall" = U A (T_"out" - T_"in") $ <eq:wall>

Produce gives off heat as it respires. For a mass $m$ and a respiration rate $r(T)$ that grows
with temperature,

$ Q_"resp" = m r(T) approx m r_0 e^(k (T - T_0)) $ <eq:resp>

with $r_0$ the rate at the reference temperature $T_0$. Door openings add a load in proportion
to the number of openings $n$ per hour and the volume of air $V$ exchanged at each one:

$ Q_"door" = n rho V c_p (T_"out" - T_"in") $ <eq:door>

The total load is the sum of @eq:wall, @eq:resp and @eq:door, with a margin of 10 % for fans
and lights.

= Results

@tab:results lists the peak load of each estimate beside the peak we measured during the week
of the largest harvest.

#figure(
  table(
    columns: (1fr, auto, auto),
    align: (left, right, right),
    stroke: none,
    table.hline(stroke: 0.7pt),
    table.header([*Estimate*], [*Peak (kW)*], [*Error*]),
    table.hline(stroke: 0.4pt),
    [Supplier rule of thumb], [24.0], [+31 %],
    [Heat balance], [16.1], [−12 %],
    [Heat balance with doors], [19.8], [+8 %],
    [Measured], [18.3], [],
    table.hline(stroke: 0.7pt),
  ),
  caption: [Peak cooling load, estimated and measured.],
) <tab:results>

The rule of thumb oversized the plant by almost a third. The heat balance without door
openings undersized it, because the doors stood open for long periods while trailers were
unloaded. With doors counted, the estimate came within 8 % of the measured peak.

= Conclusion

A heat balance that counts door openings is a good basis for sizing the plant of a small cold
store. We recommend that cooperatives log how often their doors open during one harvest before
they ask suppliers for quotes.
