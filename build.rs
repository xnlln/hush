// Gives hush.exe its icon and the version shown in its Properties window.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/hush.ico");
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" {
        return;
    }
    let icon = PathBuf::from(var("CARGO_MANIFEST_DIR")).join("assets/hush.ico");
    let version = var("CARGO_PKG_VERSION");
    let numbers = format!(
        "{},{},{},0",
        var("CARGO_PKG_VERSION_MAJOR"),
        var("CARGO_PKG_VERSION_MINOR"),
        var("CARGO_PKG_VERSION_PATCH")
    );
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "Hush"
            VALUE "ProductName", "Hush"
            VALUE "FileVersion", "{version}"
            VALUE "ProductVersion", "{version}"
            VALUE "OriginalFilename", "hush.exe"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = icon.display().to_string().replace('\\', "/")
    );
    let path = PathBuf::from(var("OUT_DIR")).join("hush.rc");
    std::fs::write(&path, rc).expect("write hush.rc");
    // Without a resource compiler the exe still works, just without an icon.
    if let Err(e) = embed_resource::compile(&path, embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=could not embed the icon: {e}");
    }
}
