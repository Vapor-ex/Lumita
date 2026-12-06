//! What the viewer and library hand to Windows (0.3): copy to the clipboard, the Share sheet,
//! desktop and lock-screen backgrounds, printing, popup menus and a small text box for album
//! names. Each is a thin wrapper over the Windows API the shell itself uses.

use std::path::{Path, PathBuf};

use lumita_media::Image;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, Result, w};

/// Copy files to the clipboard as Explorer does (paste into a folder copies them), with the
/// picture itself as a bitmap for apps that take images (Paint, Word, chat apps).
pub fn copy_to_clipboard(hwnd: HWND, paths: &[PathBuf], image: Option<&Image>) -> Result<()> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
    use windows::Win32::UI::Shell::DROPFILES;

    /// A movable global block holding `bytes`, for the clipboard (which then owns it).
    fn global(bytes: &[u8]) -> Result<HGLOBAL> {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            Ok(h)
        }
    }

    // DROPFILES, then each path as UTF-16 with a NUL, then a final NUL.
    let mut drop = vec![0u8; size_of::<DROPFILES>()];
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    // SAFETY: `drop` is exactly `size_of::<DROPFILES>()` bytes; the header is copied in as bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(
            &header as *const DROPFILES as *const u8,
            drop.as_mut_ptr(),
            drop.len(),
        );
    }
    for p in paths {
        for u in p.as_os_str().encode_wide_lossy() {
            drop.extend(u.to_le_bytes());
        }
        drop.extend([0, 0]);
    }
    drop.extend([0, 0]);

    unsafe {
        OpenClipboard(Some(hwnd))?;
        let result = (|| {
            EmptyClipboard()?;
            SetClipboardData(u32::from(CF_HDROP.0), Some(HANDLE(global(&drop)?.0)))?;
            let effect = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if effect != 0 {
                // DROPEFFECT_COPY
                SetClipboardData(effect, Some(HANDLE(global(&1u32.to_le_bytes())?.0)))?;
            }
            if let Some(img) = image {
                let hdr = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img.width as i32,
                    biHeight: img.height as i32, // bottom-up
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let mut dib = Vec::with_capacity(40 + img.pixels.len());
                // SAFETY: BITMAPINFOHEADER is plain data; its bytes are copied.
                dib.extend_from_slice(std::slice::from_raw_parts(
                    &hdr as *const BITMAPINFOHEADER as *const u8,
                    size_of::<BITMAPINFOHEADER>(),
                ));
                for y in (0..img.height).rev() {
                    let row = &img.pixels[(y * img.stride) as usize..][..img.width as usize * 4];
                    dib.extend_from_slice(row);
                }
                SetClipboardData(u32::from(CF_DIB.0), Some(HANDLE(global(&dib)?.0)))?;
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

trait EncodeWide {
    fn encode_wide_lossy(&self) -> Vec<u16>;
}

impl EncodeWide for std::ffi::OsStr {
    fn encode_wide_lossy(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

/// The handler registered with the Share sheet last time (replaced on each share).
static SHARE: std::sync::Mutex<Option<(isize, i64)>> = std::sync::Mutex::new(None);

/// Open the Windows Share sheet for these files.
pub fn share(hwnd: HWND, paths: &[PathBuf]) -> Result<()> {
    use windows::ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager};
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::{IStorageItem, StorageFile};
    use windows::Win32::UI::Shell::IDataTransferManagerInterop;
    use windows_collections::IIterable;

    // The sheet asks for the files on this (UI) thread once it opens.
    let files: Vec<PathBuf> = paths.to_vec();
    let title = match paths {
        [one] => one
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        many => format!("{} photos", many.len()),
    };
    let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()?;
    let manager: DataTransferManager = unsafe { interop.GetForWindow(hwnd)? };
    if let Ok(mut last) = SHARE.lock() {
        if let Some((_, token)) = last.take() {
            let _ = manager.RemoveDataRequested(token);
        }
        let token = manager.DataRequested(&TypedEventHandler::<
            DataTransferManager,
            DataRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                let data = args.Request()?.Data()?;
                data.Properties()?
                    .SetTitle(&HSTRING::from(title.as_str()))?;
                let mut items: Vec<Option<IStorageItem>> = Vec::new();
                for p in &files {
                    let f =
                        StorageFile::GetFileFromPathAsync(&HSTRING::from(p.as_os_str()))?.join()?;
                    items.push(Some(f.cast()?));
                }
                data.SetStorageItemsReadOnly(&IIterable::<IStorageItem>::from(items))?;
            }
            Ok(())
        }))?;
        *last = Some((hwnd.0 as isize, token));
    }
    unsafe { interop.ShowShareUIForWindow(hwnd) }
}

/// A JPEG of the photo, upright, in Lumita's data folder (`wallpaper\`), for Windows features
/// that cannot read every format or ignore the orientation tag. Alternates between two names, so
/// Windows notices a change.
pub fn upright_jpeg(path: &Path) -> std::result::Result<PathBuf, String> {
    use lumita_media::export::{self, Format};
    let dir = lumita_core::data_dir()
        .ok_or("no data folder")?
        .join("wallpaper");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let a = dir.join("Lumita background A.jpg");
    let b = dir.join("Lumita background B.jpg");
    let (dest, other) = if a.exists() { (b, a) } else { (a, b) };
    let codec = lumita_media::Codec::new().map_err(|e| e.to_string())?;
    let src = export::load(&codec, path)?;
    let bytes = export::encode(
        &codec,
        &src,
        &lumita_media::edit::Edit::default(),
        Format::Jpeg,
    )?;
    std::fs::write(&dest, bytes).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(other);
    Ok(dest)
}

/// Set the desktop background (every monitor), filling the screen.
pub fn set_wallpaper(jpeg: &Path) -> Result<()> {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{DWPOS_FILL, DesktopWallpaper, IDesktopWallpaper};
    unsafe {
        let wp: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)?;
        wp.SetPosition(DWPOS_FILL)?;
        wp.SetWallpaper(PCWSTR::null(), &HSTRING::from(jpeg.as_os_str()))
    }
}

/// Set the lock screen picture.
pub fn set_lock_screen(jpeg: &Path) -> Result<()> {
    use windows::Storage::StorageFile;
    use windows::System::UserProfile::LockScreen;
    let f = StorageFile::GetFileFromPathAsync(&HSTRING::from(jpeg.as_os_str()))?.join()?;
    LockScreen::SetImageFileAsync(&f)?.join()
}

/// Print through Windows' own picture printing (the Print verb).
pub fn print(hwnd: HWND, path: &Path) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    let r = unsafe {
        ShellExecuteW(
            Some(hwnd),
            w!("print"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    r.0 as isize > 32
}

/// A popup menu entry.
pub enum Item {
    /// (command id, label, enabled, checked)
    Command(u32, String, bool, bool),
    Sub(String, Vec<Item>),
    Separator,
}

/// Popup menus follow the dark theme (an undocumented but long-stable uxtheme switch that
/// Explorer and many apps use); without it they would be light.
pub fn dark_menus() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::PCSTR;
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        // 135: SetPreferredAppMode(ForceDark = 2); 136: FlushMenuThemes.
        if let Some(f) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(2);
        }
        if let Some(f) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

fn build(items: &[Item]) -> Result<HMENU> {
    unsafe {
        let m = CreatePopupMenu()?;
        for it in items {
            match it {
                Item::Command(id, label, enabled, checked) => {
                    let mut flags = MF_STRING;
                    if !enabled {
                        flags |= MF_GRAYED;
                    }
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    AppendMenuW(m, flags, *id as usize, &HSTRING::from(label.as_str()))?;
                }
                Item::Sub(label, sub) => {
                    let s = build(sub)?;
                    AppendMenuW(m, MF_POPUP, s.0 as usize, &HSTRING::from(label.as_str()))?;
                }
                Item::Separator => AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null())?,
            }
        }
        Ok(m)
    }
}

/// Show a popup menu at `(x, y)` (DIP in the window) and return the chosen command.
pub fn popup(hwnd: HWND, items: &[Item], x: f32, y: f32) -> Option<u32> {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    unsafe {
        let m = build(items).ok()?;
        let s = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut pt = POINT {
            x: (x * s) as i32,
            y: (y * s) as i32,
        };
        let _ = ClientToScreen(hwnd, &mut pt);
        let cmd = TrackPopupMenuEx(
            m,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(m);
        (cmd.0 > 0).then_some(cmd.0 as u32)
    }
}

/// State of the text box while it is open.
struct Ask {
    prompt: Vec<u16>,
    initial: Vec<u16>,
    result: Option<String>,
}

const ID_PROMPT: i32 = 100;
const ID_TEXT: i32 = 101;

extern "system" fn ask_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
                let st = &*(lp.0 as *const Ask);
                let _ = SetDlgItemTextW(hwnd, ID_PROMPT, PCWSTR(st.prompt.as_ptr()));
                let _ = SetDlgItemTextW(hwnd, ID_TEXT, PCWSTR(st.initial.as_ptr()));
                // Select the text, focus the box (FALSE: we set the focus).
                let edit = GetDlgItem(Some(hwnd), ID_TEXT).unwrap_or_default();
                SendMessageW(edit, 0x00B1, Some(WPARAM(0)), Some(LPARAM(-1))); // EM_SETSEL
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
                // A dark title bar like Lumita's.
                let dark = BOOL(1);
                let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                    hwnd,
                    windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &dark as *const BOOL as *const _,
                    size_of::<BOOL>() as u32,
                );
                0
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xffff) as i32;
                if id == IDOK.0 {
                    let st = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ask;
                    let mut buf = [0u16; 512];
                    let n = GetDlgItemTextW(hwnd, ID_TEXT, &mut buf) as usize;
                    if let Some(st) = st.as_mut() {
                        st.result = Some(String::from_utf16_lossy(&buf[..n]));
                    }
                    let _ = EndDialog(hwnd, 1);
                    1
                } else if id == IDCANCEL.0 {
                    let _ = EndDialog(hwnd, 0);
                    1
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
}

/// A small modal box asking for one line of text (an album name). `None`: cancelled or empty.
pub fn ask_text(owner: HWND, title: &str, prompt: &str, initial: &str) -> Option<String> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    // An in-memory dialog template (DLGTEMPLATE + four DLGITEMTEMPLATEs), in 16-bit units.
    let mut t: Vec<u16> = Vec::new();
    let dword = |t: &mut Vec<u16>, v: u32| t.extend([v as u16, (v >> 16) as u16]);
    let style =
        (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32 | (WS_POPUP | WS_CAPTION | WS_SYSMENU).0;
    dword(&mut t, style);
    dword(&mut t, 0);
    t.extend([4, 0, 0, 220, 64]); // items, x, y, cx, cy (dialog units)
    t.extend([0, 0]); // no menu, default class
    t.extend(wide(title));
    t.push(9); // point size
    t.extend(wide("Segoe UI"));
    let item = |t: &mut Vec<u16>, style: u32, rect: [u16; 4], id: u16, class: u16, text: &str| {
        if t.len() % 2 == 1 {
            t.push(0); // DWORD alignment
        }
        dword(t, style | (WS_CHILD | WS_VISIBLE).0);
        dword(t, 0);
        t.extend(rect);
        t.push(id);
        t.extend([0xFFFF, class]);
        t.extend(wide(text));
        t.push(0); // no creation data
    };
    item(&mut t, 0, [8, 8, 204, 10], ID_PROMPT as u16, 0x0082, "");
    item(
        &mut t,
        (WS_BORDER | WS_TABSTOP).0 | 0x0080, // ES_AUTOHSCROLL
        [8, 21, 204, 14],
        ID_TEXT as u16,
        0x0081,
        "",
    );
    item(
        &mut t,
        WS_TABSTOP.0 | 0x0001, // BS_DEFPUSHBUTTON
        [104, 43, 52, 14],
        IDOK.0 as u16,
        0x0080,
        "OK",
    );
    item(
        &mut t,
        WS_TABSTOP.0,
        [160, 43, 52, 14],
        IDCANCEL.0 as u16,
        0x0080,
        "Cancel",
    );
    // The template must be DWORD-aligned in memory.
    let mut aligned = vec![0u32; t.len().div_ceil(2)];
    // SAFETY: `aligned` has room for every 16-bit unit of `t` (rounded up).
    unsafe {
        std::ptr::copy_nonoverlapping(t.as_ptr(), aligned.as_mut_ptr() as *mut u16, t.len());
    }
    let mut st = Ask {
        prompt: wide(prompt),
        initial: wide(initial),
        result: None,
    };
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        DialogBoxIndirectParamW(
            Some(inst.into()),
            aligned.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(ask_proc),
            LPARAM(&mut st as *mut Ask as isize),
        );
    }
    st.result
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// A free name for a copy of `path` in `dir`: the same name, else `name (copy).ext`,
/// `name (copy 2).ext`…
pub fn free_name(dir: &Path, path: &Path, always_label: bool) -> PathBuf {
    let name = path.file_name().unwrap_or_default();
    let plain = dir.join(name);
    if !always_label && !plain.exists() {
        return plain;
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let first = dir.join(format!("{stem} (copy){ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem} (copy {n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_get_free_names() {
        let d = std::env::temp_dir().join(format!("lumita-free-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("IMG_1.jpg");
        std::fs::write(&p, b"x").unwrap();
        assert_eq!(free_name(&d, &p, true), d.join("IMG_1 (copy).jpg"));
        std::fs::write(d.join("IMG_1 (copy).jpg"), b"x").unwrap();
        assert_eq!(free_name(&d, &p, true), d.join("IMG_1 (copy 2).jpg"));
        let other = d.join("sub");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(free_name(&other, &p, false), other.join("IMG_1.jpg"));
        assert_eq!(free_name(&d, &p, false), d.join("IMG_1 (copy 2).jpg"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
