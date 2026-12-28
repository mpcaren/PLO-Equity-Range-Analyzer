fn main() {
    // fluent-dark: the standard widgets we use (ScrollView, AboutSlint) match the dark theme
    // debug builds keep the element names, which the interface tests use
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into()).with_debug_info(debug);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the Slint UI");

    windows_resources();
}

/// Windows builds: embed the icon (Explorer, taskbar, Alt-Tab), the
/// application manifest (DPI awareness, common controls, UTF-8, long paths)
/// and the version information shown in the file's Properties. Uses the
/// resource compiler of the toolchain in use (MSVC rc.exe or MinGW
/// windres); does nothing for other targets.
fn windows_resources() {
    println!("cargo:rerun-if-changed=windows/app.ico");
    println!("cargo:rerun-if-changed=windows/app.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("windows");
    // RC string literals treat '\' as an escape
    let path = |f: &str| dir.join(f).display().to_string().replace('\\', "\\\\");
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<u32> = ver.split(['.', '-', '+']).filter_map(|s| s.parse().ok()).take(3).collect();
    nums.resize(4, 0);
    let commas = nums.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico}"
1 24 "{manifest}"

1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "PLO5 Equity Lab"
      VALUE "ProductName", "PLO5 Equity Lab"
      VALUE "FileVersion", "{ver}"
      VALUE "ProductVersion", "{ver}"
      VALUE "OriginalFilename", "plo5-equity-lab-native.exe"
      VALUE "InternalName", "plo5-equity-lab-native"
      VALUE "LegalCopyright", "MIT License"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        ico = path("app.ico"),
        manifest = path("app.manifest"),
    );
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.rc");
    std::fs::write(&out, rc).expect("write app.rc");
    match embed_resource::compile(&out, embed_resource::NONE) {
        embed_resource::CompilationResult::NotAttempted(why) => println!(
            "cargo:warning=Windows resources (icon, manifest, version) not embedded: {why}. \
             Install the Windows SDK (Visual Studio Build Tools) or MinGW windres."
        ),
        r => r.manifest_optional().expect("compile the Windows resources"),
    }
}
