fn main() {
  // choc.exe's manifest keeps tauri's Common-Controls v6 dependency and adds the identity of the
  // sparse package in packaging/ (needed by UserNotificationListener). Without the package
  // registered, Windows ignores the <msix> element and Choc runs unpackaged.
  println!("cargo:rerun-if-changed=choc.exe.manifest");
  let windows = tauri_build::WindowsAttributes::new().app_manifest(include_str!("choc.exe.manifest"));
  tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows)).expect("failed to run tauri-build");
}
