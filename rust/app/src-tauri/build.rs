//! Prepares what goes into the app: the resources of Windows, and the windows from `ui/`.

use slint_build::CompilerConfiguration;

fn main() {
    // The libraries that the app needs at its start all belong to Windows. They are only taken from
    // its own folder, never from one next to the app, where somebody could have put another.
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|environment| environment == "msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    tauri_build::build();
    let configuration = CompilerConfiguration::new().with_style("fluent".into()).with_edition((1, 19));
    if let Err(e) = slint_build::compile_with_config("ui/app.slint", configuration) {
        eprintln!("the windows do not compile: {e}");
        std::process::exit(1);
    }
}
