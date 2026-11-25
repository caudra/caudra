#[path = "../../tests/js_runtime.rs"]
mod js_runtime;

fn main() {
    js_runtime::production_host_computes_through_the_code_tool_with_the_embedded_runtime();
    js_runtime::production_host_runs_mcp_snippets_with_the_embedded_runtime();
    js_runtime::production_host_computes_a_sheet_through_the_code_tool();
    js_runtime::production_host_draws_through_the_code_tool();
}
