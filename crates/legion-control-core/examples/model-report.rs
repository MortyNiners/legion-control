//! Prints the model report of this laptop (or of the tree below a folder), as the app's
//! "Send my model's data" makes it, without the app's capabilities and versions. For
//! development: `cargo run -p legion-control-core --example model-report [ROOT]`.

use legion_control_core::{read::Sysfs, report};

fn main() {
    let sysfs = match std::env::args_os().nth(1) {
        Some(root) => Sysfs::new(root),
        None => Sysfs::from_env(),
    };
    let ctx = report::Context {
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        personal_names: report::personal_names(),
        ..report::Context::default()
    };
    print!("{}", report::collect(&sysfs, &ctx).text());
}
