fn main() {
    println!("cargo:rerun-if-changed=res");
    // Without the comments, the line breaks and the indentation.
    let manifest: String = include_str!("res/app.manifest")
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("<!--"))
        .collect();
    winresource::WindowsResource::new()
        .set("ProductName", "Argus")
        .set("FileDescription", "Argus - lightweight screenshot tool")
        .set_icon("res/app.ico")
        .set_manifest(&manifest)
        .compile()
        .expect("could not compile the Windows resources");
    // Nothing in the file that is not needed to run it.
    println!("cargo:rustc-link-arg-bins=/DEBUG:NONE");
    println!("cargo:rustc-link-arg-bins=/EMITPOGOPHASEINFO");
    println!("cargo:rustc-link-arg-bins=/MERGE:.pdata=.rdata");
}
