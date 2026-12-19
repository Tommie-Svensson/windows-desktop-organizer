fn main() {
    for f in ["app.rc", "app.manifest", "assets/app.ico"] {
        println!("cargo:rerun-if-changed={f}");
    }
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let v = |k: &str| std::env::var(k).unwrap_or_else(|_| "0".into());
    let defines = [
        format!("VER_MAJOR={}", v("CARGO_PKG_VERSION_MAJOR")),
        format!("VER_MINOR={}", v("CARGO_PKG_VERSION_MINOR")),
        format!("VER_PATCH={}", v("CARGO_PKG_VERSION_PATCH")),
        format!("VER_STR=\"{}\"", v("CARGO_PKG_VERSION")),
    ];
    // Manifest (supportedOS, PerMonitorV2 — required for layered child windows), icon and version info.
    embed_resource::compile("app.rc", &defines).manifest_required().expect("compiling app.rc failed");
}
