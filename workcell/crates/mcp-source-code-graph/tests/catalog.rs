//! The neutral catalog contract.

use workcell_mcp_source_code_graph::specs;

/// Every description has to state the floor property, because a caller that reads a count as exact
/// draws a conclusion the graph cannot support.
#[test]
fn every_description_discloses_that_counts_are_floors() {
    for spec in specs() {
        let description: &str = &spec.description;
        assert!(
            description.contains("FLOOR") || description.contains("floor"),
            "{} omits the floor disclosure",
            spec.name
        );
    }
}
