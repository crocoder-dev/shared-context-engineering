use quint_connect::{quint_run, quint_test};

use super::driver::MutationCursorDriver;

#[quint_run(
    spec = "../spec/mutation_cursor.qnt",
    max_samples = 200,
    max_steps = 30,
    seed = "0xbd646ab9"
)]
fn mutation_cursor_generated_traces_refine_rust_protocol() -> impl Driver {
    MutationCursorDriver::default()
}

#[quint_test(spec = "../spec/mutation_cursor.qnt", test = "test.*", max_samples = 1)]
fn mutation_cursor_all_named_scenarios_refine_rust_protocol() -> impl Driver {
    MutationCursorDriver::default()
}
