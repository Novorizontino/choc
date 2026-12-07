fn main() {
  slint_build::compile("ui/app.slint").expect("slint build failed");
  // Icon + manifest (sparse-package identity for notifications, see res/choc.exe.manifest).
  // With the `store` feature the manifest has no <msix> element: the full package gives identity.
  println!("cargo:rerun-if-changed=res/choc.rc");
  println!("cargo:rerun-if-changed=res/choc.exe.manifest");
  println!("cargo:rerun-if-changed=res/choc-store.rc");
  println!("cargo:rerun-if-changed=res/choc-store.exe.manifest");
  println!("cargo:rerun-if-changed=../packaging/icons/icon.ico");
  println!("cargo:rerun-if-env-changed=CARGO_FEATURE_STORE");
  let rc = if std::env::var_os("CARGO_FEATURE_STORE").is_some() { "res/choc-store.rc" } else { "res/choc.rc" };
  embed_resource::compile(rc, embed_resource::NONE).manifest_required().expect("resource compile failed");
}
