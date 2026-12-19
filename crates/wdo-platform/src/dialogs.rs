//! Small modal dialogs: text prompt, colour picker and folder picker.
//!
//! They run their own message loop (like `MessageBox`), so the caller's state must tolerate
//! re-entrant window messages while they are open.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CreateFontIndirectW, DeleteObject, GetMonitorInfoW, GetSysColor, GetSysColorBrush, HBRUSH, HDC,
    HFONT, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, SetBkColor,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW};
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
use windows_core::{HSTRING, PCWSTR, w};

const EM_SETSEL: u32 = 0x00B1;

thread_local! {
    static DONE: Cell<Option<bool>> = const { Cell::new(None) };
    static EDIT: Cell<isize> = const { Cell::new(0) };
    static RESULT: RefCell<String> = const { RefCell::new(String::new()) };
}

unsafe extern "system" fn prompt_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            if id == IDOK.0 {
                let edit = HWND(EDIT.with(Cell::get) as *mut _);
                let n = unsafe { GetWindowTextLengthW(edit) } as usize;
                let mut buf = vec![0u16; n + 1];
                let got = unsafe { GetWindowTextW(edit, &mut buf) } as usize;
                RESULT.with(|r| *r.borrow_mut() = String::from_utf16_lossy(&buf[..got]));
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
        WM_CTLCOLORSTATIC => {
            // Label on the window background colour (default is the grey dialog colour).
            unsafe {
                let hdc = HDC(wp.0 as *mut _);
                SetBkColor(hdc, COLORREF(GetSysColor(COLOR_WINDOW)));
                return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize);
            }
        }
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

/// Ask for a line of text. Returns `None` if cancelled. Shown near the mouse cursor.
pub fn prompt_text(title: &str, label: &str, initial: &str) -> Option<String> {
    let at = cursor();
    let (dpi, work) = monitor_at(at);
    let s = |v: i32| v * dpi as i32 / 96;
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(prompt_proc),
            hInstance: hinst.into(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
            lpszClassName: w!("WDO.Prompt"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let (ww, wh) = (s(400), s(150));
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
        let font = message_font(dpi);
        let child = |class: PCWSTR, text: &str, style: u32, ex: WINDOW_EX_STYLE, r: (i32, i32, i32, i32), id: i32| {
            let h = CreateWindowExW(
                ex,
                class,
                &HSTRING::from(text),
                windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                s(r.0),
                s(r.1),
                s(r.2),
                s(r.3),
                Some(hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(id as isize as *mut _)),
                Some(hinst.into()),
                None,
            )
            .ok();
            if let (Some(h), Some(f)) = (h, font) {
                SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            }
            h
        };
        child(w!("STATIC"), label, 0, WINDOW_EX_STYLE(0), (14, 12, 360, 20), -1);
        let edit = child(
            w!("EDIT"),
            initial,
            (WS_TABSTOP | WS_BORDER).0 | ES_AUTOHSCROLL as u32,
            WINDOW_EX_STYLE(0),
            (14, 36, 356, 24),
            100,
        )?;
        child(
            w!("BUTTON"),
            "OK",
            WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
            WINDOW_EX_STYLE(0),
            (196, 72, 84, 28),
            IDOK.0,
        );
        child(
            w!("BUTTON"),
            "Cancel",
            WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
            WINDOW_EX_STYLE(0),
            (286, 72, 84, 28),
            IDCANCEL.0,
        );
        EDIT.with(|e| e.set(edit.0 as isize));
        DONE.with(|d| d.set(None));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));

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
        if DONE.with(Cell::get) == Some(true) {
            let t = RESULT.with(|r| r.borrow().trim().to_string());
            (!t.is_empty()).then_some(t)
        } else {
            None
        }
    }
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
