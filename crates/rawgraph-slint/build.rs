fn main() {
    // SVG icons (assets/icons) are embedded in the binary; nothing is read from disk at run time.
    let config = slint_build::CompilerConfiguration::new().embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).unwrap();
}
