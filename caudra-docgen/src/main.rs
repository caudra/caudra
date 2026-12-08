#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

mod gen_commands;
mod gen_config;
mod gen_keybindings;
mod gen_lua_api;
mod gen_plugins;
mod gen_providers;
mod gen_reference_configs;
mod gen_regions;
mod gen_tools;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use caudra_config::files;

const CONTENT_DIR: &str = "docs/content";
const EXAMPLES_DIR: &str = "docs/examples";

type Page = (&'static str, fn() -> String);

/// One entry per generated page. Every generator is a slow, self-contained
/// string build (it boots a Lua host, walks the tool registry, and so on), so
/// they each get a thread.
const PAGES: [Page; 8] = [
    ("tools", gen_tools::generate),
    ("plugins", gen_plugins::generate),
    ("providers", gen_providers::generate),
    ("configuration", gen_config::generate),
    (gen_reference_configs::SLUG, gen_reference_configs::generate),
    ("lua-api", gen_lua_api::generate),
    ("keybindings", gen_keybindings::generate),
    ("commands", gen_commands::generate),
];

fn page_path(section: &str) -> PathBuf {
    repository_path(CONTENT_DIR).join(format!("{section}.md"))
}

fn repository_path(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("docgen is a workspace member")
        .join(path)
}

fn page_header(title: &str, description: &str) -> String {
    format!(
        "---\ntitle: {}\ndescription: {}\n---\n\n",
        serde_json::to_string(title).expect("title string"),
        serde_json::to_string(description).expect("description string"),
    )
}

/// Hand-written pages, with every generated region brought up to date.
fn spliced_pages() -> Vec<(PathBuf, String)> {
    let mut pages: BTreeMap<&str, String> = BTreeMap::new();
    for region in gen_regions::REGIONS {
        let path = page_path(region.page);
        let page = pages.entry(region.page).or_insert_with(|| {
            fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        });
        *page = region
            .splice(page)
            .unwrap_or_else(|error| panic!("{}: region {}: {error}", path.display(), region.name));
    }
    pages
        .into_iter()
        .map(|(section, page)| (page_path(section), page))
        .collect()
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    println!("wrote {}", path.display());
}

fn check_file(path: &Path, expected: &str) -> bool {
    match fs::read_to_string(path) {
        Ok(existing) if existing == expected => {
            println!("ok {}", path.display());
            true
        }
        Ok(_) => {
            println!("mismatch {}", path.display());
            false
        }
        Err(_) => {
            println!("missing {}", path.display());
            false
        }
    }
}

fn main() -> ExitCode {
    caudra_providers::model_data::initialize_bundled();
    let check = std::env::args().any(|a| a == "--check");

    let pages = thread::scope(|scope| {
        let running = PAGES.map(|(section, generate)| (page_path(section), scope.spawn(generate)));
        running.map(|(path, page)| (path, page.join().unwrap()))
    });
    let examples = files::examples().filter_map(|file| {
        let path =
            repository_path(EXAMPLES_DIR).join(gen_reference_configs::example_file_name(file));
        file.reference().map(|reference| (path, reference))
    });
    let outputs: Vec<(PathBuf, String)> = pages
        .into_iter()
        .chain(examples)
        .chain(spliced_pages())
        .collect();

    if check {
        let mismatches = outputs
            .iter()
            .filter(|(path, content)| !check_file(path, content))
            .count();
        if mismatches == 0 {
            ExitCode::SUCCESS
        } else {
            eprintln!("docs out of date, run `make gen-docs` to update");
            ExitCode::FAILURE
        }
    } else {
        for (path, content) in &outputs {
            write_file(path, content);
        }
        ExitCode::SUCCESS
    }
}
