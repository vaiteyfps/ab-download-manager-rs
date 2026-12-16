fn main() {
    tauri_build::build();
    // The windows (Slint markup in ui/), compiled into Rust code.
    slint_build::compile_with_config("ui/app.slint", slint_build::CompilerConfiguration::new().with_style("fluent".into()))
        .expect("the UI markup does not compile");
}
