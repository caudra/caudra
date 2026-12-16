use std::process::ExitCode;

use caudra_agent::code::sheet::engine;

#[path = "../../tests/js_runtime.rs"]
mod js_runtime;

fn main() -> ExitCode {
    if let Some(code) = engine::run_if_asked() {
        return code;
    }
    js_runtime::production_host_computes_through_the_code_tool_with_the_embedded_runtime();
    js_runtime::production_host_runs_mcp_snippets_with_the_embedded_runtime();
    js_runtime::production_host_computes_a_sheet_through_the_code_tool();
    js_runtime::production_host_draws_through_the_code_tool();
    js_runtime::production_host_runs_a_command_in_a_computer_through_the_code_tool();
    js_runtime::production_host_throws_when_a_command_in_a_computer_times_out();
    ExitCode::SUCCESS
}
