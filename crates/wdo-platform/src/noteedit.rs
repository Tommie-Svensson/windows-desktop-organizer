//! In-place editor for sticky notes: a borderless popup with a multi-line edit control laid
//! exactly over the note body, in the note's colour. Typing happens there; clicking anywhere
//! else (or Esc) closes it and the text is drawn into the note again.
//!
//! Runs its own message loop like the other dialogs, so callers must tolerate re-entrant
//! window messages while it is open.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DeleteObject, FF_DONTCARE,
    FW_NORMAL, FillRect, GetStockObject, HBRUSH, HDC, HGDIOBJ, NULL_BRUSH, OUT_DEFAULT_PRECIS, SetBkColor,
    SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE, GetClientRect,
    GetMessageW, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_IBEAM, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassExW, SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow, TranslateMessage, WA_INACTIVE,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE, WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN, WM_QUIT,
    WM_SETFONT, WNDCLASSEXW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_core::{HSTRING, w};

use wdo_core::Rect;

const EM_SETSEL: u32 = 0x00B1;
const EM_SETMARGINS: u32 = 0x00D3;
const EC_LEFTMARGIN: usize = 1;
const EC_RIGHTMARGIN: usize = 2;

thread_local! {
    static DONE: Cell<bool> = const { Cell::new(false) };
    static BG: Cell<(u32, isize)> = const { Cell::new((0, 0)) };
}

fn bg_brush() -> (COLORREF, HBRUSH) {
    let (c, b) = BG.with(Cell::get);
    (COLORREF(c), HBRUSH(b as *mut _))
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => DONE.with(|d| d.set(true)),
        WM_CLOSE => {
            DONE.with(|d| d.set(true));
            return LRESULT(0);
        }
        WM_ERASEBKGND => unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(HDC(wp.0 as *mut _), &rc, bg_brush().1);
            return LRESULT(1);
        },
        WM_CTLCOLOREDIT => unsafe {
            let hdc = HDC(wp.0 as *mut _);
            SetTextColor(hdc, COLORREF(0x00F5_F5F5));
            SetBkColor(hdc, bg_brush().0);
            return LRESULT(bg_brush().1.0 as isize);
        },
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Edit `text` over the note body `rect` (screen px). `rgb` = opaque background 0xRRGGBB,
/// `font_px` = text size. Returns the new text (also when unchanged), `None` on app shutdown.
pub fn edit_note(rect: Rect, text: &str, rgb: u32, font_px: i32) -> Option<String> {
    let cref = COLORREF(((rgb >> 16) & 0xFF) | (rgb & 0xFF00) | ((rgb & 0xFF) << 16));
    unsafe {
        let brush = CreateSolidBrush(cref);
        BG.with(|b| b.set((cref.0, brush.0 as isize)));
        let hinst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_IBEAM).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(NULL_BRUSH).0),
            lpszClassName: w!("WDO.NoteEditor"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let popup = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("WDO.NoteEditor"),
            w!("Note"),
            WS_POPUP,
            rect.x,
            rect.y,
            rect.w.max(60),
            rect.h.max(40),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        // Edit control text uses \r\n line breaks.
        let initial = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &HSTRING::from(initial),
            // No scrollbar (matches the drawn note); the view still follows the caret.
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32),
            8,
            10,
            (rect.w - 16).max(40),
            (rect.h - 18).max(30),
            Some(popup),
            Some(HMENU(100 as *mut _)),
            Some(hinst.into()),
            None,
        )
        .ok();
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            w!("Segoe UI"),
        );
        if let Some(e) = edit {
            SendMessageW(e, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            SendMessageW(e, EM_SETMARGINS, Some(WPARAM(EC_LEFTMARGIN | EC_RIGHTMARGIN)), Some(LPARAM(6 | (6 << 16))));
        }
        DONE.with(|d| d.set(false));
        let _ = ShowWindow(popup, SW_SHOW);
        let _ = SetForegroundWindow(popup);
        if let Some(e) = edit {
            let _ = SetFocus(Some(e));
            // Caret at the end of the text.
            let len = GetWindowTextLengthW(e) as usize;
            SendMessageW(e, EM_SETSEL, Some(WPARAM(len)), Some(LPARAM(len as isize)));
        }
        let mut msg = MSG::default();
        let mut quit = false;
        while !DONE.with(Cell::get) {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                quit = msg.message == WM_QUIT;
                break;
            }
            if msg.message == WM_KEYDOWN && Some(msg.hwnd) == edit {
                if msg.wParam.0 == VK_ESCAPE.0 as usize {
                    break;
                }
                // Ctrl+A selects all (not built into multi-line edit controls).
                if msg.wParam.0 == 'A' as usize && GetKeyState(VK_CONTROL.0 as i32) < 0 {
                    SendMessageW(msg.hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let result = edit.map(|e| {
            let n = GetWindowTextLengthW(e) as usize;
            let mut buf = vec![0u16; n + 1];
            let got = GetWindowTextW(e, &mut buf) as usize;
            String::from_utf16_lossy(&buf[..got]).replace("\r\n", "\n")
        });
        let _ = DestroyWindow(popup);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));
        if quit {
            PostQuitMessage(msg.wParam.0 as i32);
            return None;
        }
        result
    }
}
