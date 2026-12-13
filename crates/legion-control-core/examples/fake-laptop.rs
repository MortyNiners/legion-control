//! Builds a fake laptop (`tests/models/`) into an empty directory, to run the service and the app
//! against it (CONTRIBUTING.md, "Fake laptops"):
//! `fake-laptop <model or file.txt> <directory>`, or `fake-laptop --list`.

use std::path::Path;
use std::process::ExitCode;

use legion_control_core::fake::Model;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [list] if list == "--list" => {
            for name in Model::names() {
                println!("{name}");
            }
            ExitCode::SUCCESS
        }
        [model, dir] => {
            let model = if model.ends_with(".txt") {
                Model::file(Path::new(model))
            } else {
                Model::named(model)
            };
            match model.and_then(|model| model.build(Path::new(dir))) {
                Ok(_) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("fake-laptop: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("usage: fake-laptop <model or file.txt> <empty directory> | --list");
            ExitCode::from(2)
        }
    }
}
