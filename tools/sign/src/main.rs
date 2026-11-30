//! `choc-sign <key file> <file>`: writes `<file>.sig`, the updater signature of `file`.
//!
//! Same format as the Tauri CLI (`tauri signer sign` / the bundler's updater artifacts), so the
//! key from the Tauri days keeps working and both the web v0.1.x and the native updater accept it:
//! - the key file (`~/.tauri/choc.key`) is base64 of a minisign secret key box; the password
//!   comes from `CHOC_SIGNING_KEY_PASSWORD` (empty when unset, like Choc's key);
//! - the signature is minisign's (prehashed), trusted comment `timestamp:<unix>\tfile:<name>`,
//!   untrusted comment "signature from tauri secret key";
//! - the `.sig` file holds base64 of the signature box text (the value of `signature` in
//!   latest.json).
//!
//! The key is never printed.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use minisign::{SecretKeyBox, sign};

fn run() -> Result<PathBuf, String> {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let [key_path, file_path] = &args[..] else {
    return Err("usage: choc-sign <key file> <file>".into());
  };
  let key_b64 = std::fs::read_to_string(key_path).map_err(|e| format!("cannot read the key file: {e}"))?;
  let key_text = STANDARD.decode(key_b64.trim()).map_err(|_| "the key file is not base64".to_string())?;
  let key_text = String::from_utf8(key_text).map_err(|_| "the key file does not hold a minisign key".to_string())?;
  let password = std::env::var("CHOC_SIGNING_KEY_PASSWORD").unwrap_or_default();
  let sk = SecretKeyBox::from_string(&key_text)
    .and_then(|b| b.into_secret_key(Some(password)))
    .map_err(|e| format!("cannot decode the secret key: {e}"))?;

  let path = PathBuf::from(file_path);
  let name = path.file_name().and_then(|n| n.to_str()).ok_or("bad file name")?.to_string();
  let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
  let trusted = format!("timestamp:{secs}\tfile:{name}");
  let data = BufReader::new(File::open(&path).map_err(|e| format!("cannot open {file_path}: {e}"))?);
  let sig = sign(None, &sk, data, Some(&trusted), Some("signature from tauri secret key"))
    .map_err(|e| format!("signing failed: {e}"))?;
  let out = PathBuf::from(format!("{file_path}.sig"));
  std::fs::write(&out, STANDARD.encode(sig.to_string())).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
  Ok(out)
}

fn main() {
  match run() {
    Ok(out) => println!("signed: {}", out.display()),
    Err(e) => {
      eprintln!("choc-sign: {e}");
      std::process::exit(1);
    }
  }
}
