use wesl::Compiler;

fn build_artifact(shader: &str, artifact: &str, features: &[&str]) {
    let mut compiler = Compiler::default();
    for feature in features {
        compiler.options.features.set(feature, true);
    }
    let compile_result = compiler
        .compile(format!("src/shaders/{shader}.wesl"))
        .unwrap_or_else(|error| panic!("{error}"));
    compile_result.emit_rerun_if_changed();
    compile_result.write_artifact(artifact);
}

fn main() {
    build_artifact("mesh", "mesh", &[]);
    build_artifact("mesh", "mesh_multiview", &["multiview"]);
    build_artifact("grid", "grid", &[]);
    build_artifact("sky", "sky", &[]);
    build_artifact("raytrace", "raytrace", &[]);
    build_artifact("blit", "blit", &[]);
}
