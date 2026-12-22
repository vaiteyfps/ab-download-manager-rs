//! Prepares what goes into the app: the resources of Windows, and the windows from `ui/`.

use slint_build::CompilerConfiguration;

fn main() {
    tauri_build::build();
    let configuration = CompilerConfiguration::new().with_style("fluent".into()).with_edition((1, 19));
    if let Err(e) = slint_build::compile_with_config("ui/app.slint", configuration) {
        eprintln!("the windows do not compile: {e}");
        std::process::exit(1);
    }
}
