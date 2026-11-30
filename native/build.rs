fn main() {
  slint_build::compile("ui/app.slint").expect("slint build failed");
  // Icon + manifest (sparse-package identity for notifications, see res/choc.exe.manifest).
  println!("cargo:rerun-if-changed=res/choc.rc");
  println!("cargo:rerun-if-changed=res/choc.exe.manifest");
  println!("cargo:rerun-if-changed=../packaging/icons/icon.ico");
  embed_resource::compile("res/choc.rc", embed_resource::NONE).manifest_required().expect("resource compile failed");
}
