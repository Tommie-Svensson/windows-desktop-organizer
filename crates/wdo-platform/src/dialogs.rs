//! Small modal dialogs: text prompt, colour picker and folder picker.
//!
//! They run their own message loop (like `MessageBox`), so the caller's state must tolerate
//! re-entrant window messages while they are open.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CreateFontIndirectW, DeleteObject, GetMonitorInfoW, GetSysColor, GetSysColorBrush, HBRUSH, HDC,
    HFONT, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, SetBkColor,
};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, DrawTextW, FillRect, GetDC, ReleaseDC, SelectObject,
    SetTextColor,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
    GetCursorPos, GetMessageW, GetWindowTextLengthW, GetWindowTextW, IDCANCEL, IDOK, IsDialogMessageW, MSG,
    NONCLIENTMETRICSW, PostQuitMessage, RegisterClassExW, SPI_GETNONCLIENTMETRICS, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetForegroundWindow, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_QUIT, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_DLGMODALFRAME, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, HMENU, IDC_ARROW, LoadCursorW, WINDOW_STYLE, WM_CTLCOLOREDIT, WM_ERASEBKGND,
};
use windows_core::{BOOL, HSTRING, PCWSTR, w};

const EM_SETSEL: u32 = 0x00B1;
const SS_NOPREFIX: u32 = 0x80;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DARK_BG: u32 = 0x00202020; // COLORREF = 0x00BBGGRR
const DARK_EDIT: u32 = 0x002D2D2D;
const DARK_TEXT: u32 = 0x00F0F0F0;

thread_local! {
    static DONE: Cell<Option<bool>> = const { Cell::new(None) };
    static EDIT: Cell<isize> = const { Cell::new(0) };
    static RESULT: RefCell<String> = const { RefCell::new(String::new()) };
    static DARK: Cell<bool> = const { Cell::new(false) };
    static BRUSHES: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

fn dark_brushes() -> (HBRUSH, HBRUSH) {
    let (mut bg, mut ed) = BRUSHES.with(Cell::get);
    if bg == 0 {
        unsafe {
            bg = CreateSolidBrush(COLORREF(DARK_BG)).0 as isize;
            ed = CreateSolidBrush(COLORREF(DARK_EDIT)).0 as isize;
        }
        BRUSHES.with(|b| b.set((bg, ed)));
    }
    (HBRUSH(bg as *mut _), HBRUSH(ed as *mut _))
}

unsafe extern "system" fn prompt_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let dark = DARK.with(Cell::get);
    match msg {
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            if id == IDOK.0 {
                let edit = HWND(EDIT.with(Cell::get) as *mut _);
                if !edit.is_invalid() {
                    let n = unsafe { GetWindowTextLengthW(edit) } as usize;
                    let mut buf = vec![0u16; n + 1];
                    let got = unsafe { GetWindowTextW(edit, &mut buf) } as usize;
                    RESULT.with(|r| *r.borrow_mut() = String::from_utf16_lossy(&buf[..got]));
                }
                DONE.with(|d| d.set(Some(true)));
                return LRESULT(0);
            }
            if id == IDCANCEL.0 {
                DONE.with(|d| d.set(Some(false)));
                return LRESULT(0);
            }
        }
        WM_CLOSE => {
            DONE.with(|d| d.set(Some(false)));
            return LRESULT(0);
        }
        WM_ERASEBKGND => unsafe {
            let hdc = HDC(wp.0 as *mut _);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let brush = if dark { dark_brushes().0 } else { GetSysColorBrush(COLOR_WINDOW) };
            FillRect(hdc, &rc, brush);
            return LRESULT(1);
        },
        WM_CTLCOLORSTATIC => unsafe {
            let hdc = HDC(wp.0 as *mut _);
            if dark {
                SetTextColor(hdc, COLORREF(DARK_TEXT));
                SetBkColor(hdc, COLORREF(DARK_BG));
                return LRESULT(dark_brushes().0.0 as isize);
            }
            SetBkColor(hdc, COLORREF(GetSysColor(COLOR_WINDOW)));
            return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize);
        },
        WM_CTLCOLOREDIT if dark => unsafe {
            let hdc = HDC(wp.0 as *mut _);
            SetTextColor(hdc, COLORREF(DARK_TEXT));
            SetBkColor(hdc, COLORREF(DARK_EDIT));
            return LRESULT(dark_brushes().1.0 as isize);
        },
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// DPI and work area of the monitor containing `pt`.
fn monitor_at(pt: POINT) -> (u32, RECT) {
    unsafe {
        let hm = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(hm, &mut mi);
        (dx, mi.rcWork)
    }
}

fn message_font(dpi: u32) -> Option<HFONT> {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0).0,
            dpi,
        )
        .ok()?;
        let f = CreateFontIndirectW(&ncm.lfMessageFont);
        (!f.is_invalid()).then_some(f)
    }
}

/// Height (px) of `text` wrapped to `width` px in `font`.
fn text_height(font: Option<HFONT>, text: &str, width: i32) -> i32 {
    unsafe {
        let dc = GetDC(None);
        let old = font.map(|f| SelectObject(dc, HGDIOBJ(f.0)));
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT { left: 0, top: 0, right: width, bottom: 0 };
        DrawTextW(dc, &mut wide, &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        if let Some(o) = old {
            SelectObject(dc, o);
        }
        ReleaseDC(None, dc);
        rc.bottom - rc.top
    }
}

/// Our own small modal dialog (follows the dark/light appearance). With `edit` it asks for a
/// line of text; without, it is a yes/no question. Returns `None` when cancelled.
fn run_dialog(title: &str, label: &str, edit: Option<&str>, ok: &str, cancel: &str) -> Option<String> {
    let at = cursor();
    let (dpi, work) = monitor_at(at);
    let s = |v: i32| v * dpi as i32 / 96;
    let dark = crate::theme::is_dark();
    DARK.with(|d| d.set(dark));
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(prompt_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("WDO.Prompt"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let font = message_font(dpi);
        let inner_w = 420;
        let label_h = (text_height(font, label, s(inner_w)) * 96 / dpi as i32).max(20);
        let edit_h = if edit.is_some() { 38 } else { 0 };
        let client_h = 14 + label_h + 12 + edit_h + 30 + 14;
        let (ww, wh) = (s(inner_w + 28 + 16), s(client_h + 40));
        let x = (at.x - ww / 2).clamp(work.left, (work.right - ww).max(work.left));
        let y = (at.y - wh / 3).clamp(work.top, (work.bottom - wh).max(work.top));
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_TOPMOST,
            w!("WDO.Prompt"),
            &HSTRING::from(title),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            ww,
            wh,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let on: BOOL = BOOL::from(dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_USE_IMMERSIVE_DARK_MODE as i32),
            &on as *const _ as *const _,
            size_of::<BOOL>() as u32,
        );
        let child = |class: PCWSTR, text: &str, style: u32, r: (i32, i32, i32, i32), id: i32| {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                s(r.0),
                s(r.1),
                s(r.2),
                s(r.3),
                Some(hwnd),
                Some(HMENU(id as isize as *mut _)),
                Some(hinst.into()),
                None,
            )
            .ok();
            if let (Some(h), Some(f)) = (h, font) {
                SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            }
            h
        };
        child(w!("STATIC"), label, SS_NOPREFIX, (14, 14, inner_w, label_h), -1);
        let mut y0 = 14 + label_h + 12;
        let edit_hwnd = match edit {
            Some(initial) => {
                let e = child(
                    w!("EDIT"),
                    initial,
                    (WS_TABSTOP | WS_BORDER).0 | ES_AUTOHSCROLL as u32,
                    (14, y0, inner_w, 26),
                    100,
                )?;
                if dark {
                    let _ = SetWindowTheme(e, w!("DarkMode_CFD"), PCWSTR::null());
                }
                y0 += 38;
                Some(e)
            }
            None => None,
        };
        let bw = 96;
        let okb = child(
            w!("BUTTON"),
            ok,
            WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
            (14 + inner_w - 2 * bw - 8, y0, bw, 30),
            IDOK.0,
        );
        let cb = child(
            w!("BUTTON"),
            cancel,
            WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
            (14 + inner_w - bw, y0, bw, 30),
            IDCANCEL.0,
        );
        if dark {
            for b in [okb, cb].into_iter().flatten() {
                crate::theme::allow_dark(b);
                let _ = SetWindowTheme(b, w!("DarkMode_Explorer"), PCWSTR::null());
            }
        }
        EDIT.with(|e| e.set(edit_hwnd.map(|h| h.0 as isize).unwrap_or(0)));
        DONE.with(|d| d.set(None));
        RESULT.with(|r| r.borrow_mut().clear());
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        match (edit_hwnd, okb) {
            (Some(e), _) => {
                let _ = SetFocus(Some(e));
                SendMessageW(e, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            (None, Some(b)) => {
                let _ = SetFocus(Some(b));
            }
            _ => {}
        }

        let mut msg = MSG::default();
        let mut quit = false;
        while DONE.with(Cell::get).is_none() {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                quit = msg.message == WM_QUIT;
                break;
            }
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = DestroyWindow(hwnd);
        if let Some(f) = font {
            let _ = DeleteObject(HGDIOBJ(f.0));
        }
        if quit {
            PostQuitMessage(msg.wParam.0 as i32);
            return None;
        }
        (DONE.with(Cell::get) == Some(true)).then(|| RESULT.with(|r| r.borrow().trim().to_string()))
    }
}

/// Ask for a line of text. Returns `None` if cancelled or empty. Shown near the mouse cursor.
pub fn prompt_text(title: &str, label: &str, initial: &str) -> Option<String> {
    run_dialog(title, label, Some(initial), "OK", "Cancel").filter(|t| !t.is_empty())
}

/// Yes/No question (themed like the menus). True = yes.
pub fn confirm(title: &str, text: &str, yes: &str, no: &str) -> bool {
    run_dialog(title, text, None, yes, no).is_some()
}

thread_local! {
    static CUSTOM: RefCell<[COLORREF; 16]> = const { RefCell::new([COLORREF(0x00FF_FFFF); 16]) };
}

/// Windows colour dialog. `rgb` = 0xRRGGBB. Returns the chosen 0xRRGGBB.
pub fn choose_color(owner: HWND, rgb: u32) -> Option<u32> {
    let to_ref = |c: u32| COLORREF(((c >> 16) & 0xFF) | (c & 0xFF00) | ((c & 0xFF) << 16));
    CUSTOM.with(|cust| {
        let mut cust = cust.borrow_mut();
        let mut cc = CHOOSECOLORW {
            lStructSize: size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: owner,
            rgbResult: to_ref(rgb),
            lpCustColors: cust.as_mut_ptr(),
            Flags: CC_RGBINIT | CC_FULLOPEN,
            ..Default::default()
        };
        unsafe { ChooseColorW(&mut cc).as_bool() }.then(|| {
            let c = cc.rgbResult.0;
            ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
        })
    })
}

/// Folder picker. Returns the chosen file-system path.
pub fn pick_folder(owner: HWND, title: &str, initial: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dlg.SetTitle(&HSTRING::from(title));
        if let Some(p) = initial
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(p.as_os_str()), None)
        {
            let _ = dlg.SetFolder(&item);
        }
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(std::path::PathBuf::from)
    }
}
