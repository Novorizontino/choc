//! Starts programs as children of Explorer instead of Choc, like the real taskbar does: a
//! program started with plain ShellExecute is Choc's child, so Task Manager groups it (and its
//! memory) under Choc, and it inherits Choc's environment.
//!
//! The request goes to the desktop's shell view through `IShellDispatch2::ShellExecute`, which
//! Explorer runs in its own process ("launch unelevated as Explorer's child"). Callers fall back
//! to their own ShellExecute when Explorer is not reachable (no shell, Explorer restarting).

use std::mem::ManuallyDrop;

use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_I4, VariantClear};
use windows::Win32::UI::Shell::{
  IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND,
  SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{BSTR, Interface};

/// Owns a VARIANT and clears it (freeing its BSTR) on drop.
struct Var(VARIANT);

impl Var {
  fn empty() -> Self {
    Var(VARIANT::default())
  }

  fn str(s: &str) -> Self {
    let mut v = VARIANT::default();
    unsafe {
      let inner = &mut *v.Anonymous.Anonymous;
      inner.vt = VT_BSTR;
      inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
    }
    Var(v)
  }

  fn int(i: i32) -> Self {
    let mut v = VARIANT::default();
    unsafe {
      let inner = &mut *v.Anonymous.Anonymous;
      inner.vt = VT_I4;
      inner.Anonymous.lVal = i;
    }
    Var(v)
  }
}

impl Drop for Var {
  fn drop(&mut self) {
    unsafe {
      let _ = VariantClear(&mut self.0);
    }
  }
}

/// The Shell.Application object of the desktop window, which lives in Explorer.
fn desktop_shell() -> windows::core::Result<IShellDispatch2> {
  unsafe {
    let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
    // CSIDL_DESKTOP (0): the desktop window.
    let loc = Var::int(0);
    let root = Var::empty();
    let mut hwnd = 0i32;
    let disp = windows.FindWindowSW(&loc.0, &root.0, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
    let sp: IServiceProvider = disp.cast()?;
    let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
    let view = browser.QueryActiveShellView()?;
    let background: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
    let folder: IShellFolderViewDual = background.cast()?;
    folder.Application()?.cast()
  }
}

/// Opens `file` (exe, document, .lnk, `shell:`/`ms-settings:` URI) with `args`, started in `dir`
/// (None: the shell's default), from Explorer's process. Asynchronous: Explorer reports
/// failures itself. STA thread (calls `com_init`).
pub fn open(file: &str, args: Option<&str>, dir: Option<&str>) -> windows::core::Result<()> {
  open_verb(file, args, dir, "open")
}

/// `open` with another verb (`runas`: elevated, after the consent prompt).
pub fn open_verb(file: &str, args: Option<&str>, dir: Option<&str>, verb: &str) -> windows::core::Result<()> {
  crate::com_init();
  let shell = desktop_shell()?;
  crate::allow_foreground();
  let args = args.filter(|a| !a.trim().is_empty()).map_or_else(Var::empty, Var::str);
  let dir = dir.filter(|d| !d.is_empty()).map_or_else(Var::empty, Var::str);
  let verb = Var::str(verb);
  let show = Var::int(SW_SHOWNORMAL.0);
  unsafe { shell.ShellExecute(&BSTR::from(file), &args.0, &dir.0, &verb.0, &show.0) }
}
