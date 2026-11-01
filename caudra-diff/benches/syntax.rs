//! `diff()` over three golden pairs and one large generated pair: many small
//! functions, a rename in every seventh, and two functions swapped.

#[path = "../tests/support/golden.rs"]
mod golden;

use std::hint::black_box;
use std::path::Path;

use caudra_diff::diff;
use criterion::{Criterion, criterion_group, criterion_main};

use golden::{GOLDEN_DIR, Side, load_cases};

const GOLDEN_CASES: [&str; 3] = [
    "rust/extract_function.rs",
    "typescript/jsx_reorder.tsx",
    "python/move_into_block.py",
];
const LARGE_PATH: &str = "large.rs";
const LARGE_FUNCTIONS: usize = 1000;
const RENAME_EVERY: usize = 7;
const SWAPPED: (usize, usize) = (1, LARGE_FUNCTIONS - 2);
const OLD_NAME: &str = "sum";
const NEW_NAME: &str = "accumulate";

fn function(index: usize, name: &str) -> String {
    format!(
        "fn {name}_{index}(input: &[u64]) -> u64 {{\n    let mut total = 0;\n    for value in input {{\n        total += value * {index};\n    }}\n    total\n}}\n\n"
    )
}

fn large_pair() -> (String, String) {
    let before = (0..LARGE_FUNCTIONS)
        .map(|index| function(index, OLD_NAME))
        .collect();
    let mut after: Vec<String> = (0..LARGE_FUNCTIONS)
        .map(|index| match index % RENAME_EVERY {
            0 => function(index, NEW_NAME),
            _ => function(index, OLD_NAME),
        })
        .collect();
    after.swap(SWAPPED.0, SWAPPED.1);
    (before, after.concat())
}

fn bench(c: &mut Criterion) {
    let cases = load_cases(Path::new(GOLDEN_DIR)).unwrap_or_else(|error| panic!("{error}"));
    for name in GOLDEN_CASES {
        let case = cases
            .iter()
            .find(|case| case.name == name)
            .unwrap_or_else(|| panic!("no golden named {name}"));
        let (before, after) = (case.side(Side::Before), case.side(Side::After));
        c.bench_function(name, |b| {
            b.iter(|| diff(Some(&case.path), black_box(before), black_box(after)))
        });
    }
    let (before, after) = large_pair();
    c.bench_function(LARGE_PATH, |b| {
        b.iter(|| {
            diff(
                Some(Path::new(LARGE_PATH)),
                black_box(&before),
                black_box(&after),
            )
        })
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
