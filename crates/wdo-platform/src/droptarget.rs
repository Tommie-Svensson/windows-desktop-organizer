//! OLE drop target for folder views: files dragged onto a folder view (from the desktop, Explorer
//! or another folder view) go into the shown folder — or into the subfolder under the cursor —
//! with Explorer's own semantics (move on the same drive, copy across drives, Shift/Ctrl/Alt,
//! right-drag menu). We forward every call to the folder's shell drop target and show the shell
//! drag image via `IDropTargetHelper`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CLSID_DragDropHelper, IDropTargetHelper, IShellItem, SHCreateItemFromParsingName,
};
use windows_core::{HSTRING, Ref, implement};

/// COM objects must be `Send + Sync`; the per-view state (COM pointers, not thread-safe) lives in a
/// thread-local on the UI thread, where OLE delivers all calls (STA).
#[implement(IDropTarget, Agile = false)]
struct FolderDrop {
    body: isize,
}

#[derive(Default)]
struct DropState {
    helper: Option<IDropTargetHelper>,
    data: Option<IDataObject>,
    /// Folder currently targeted and its shell drop target.
    inner: Option<(PathBuf, IDropTarget)>,
}

thread_local! {
    static STATES: RefCell<HashMap<isize, DropState>> = RefCell::new(HashMap::new());
}

fn with_state<R>(body: isize, f: impl FnOnce(&mut DropState) -> R) -> R {
    STATES.with(|s| f(s.borrow_mut().entry(body).or_default()))
}

fn shell_target(folder: &std::path::Path) -> Option<IDropTarget> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None).ok()?;
        item.BindToHandler(None, &BHID_SFUIObject).ok()
    }
}

impl FolderDrop {
    fn hwnd(&self) -> HWND {
        HWND(self.body as *mut _)
    }

    /// Make sure the inner target matches the folder under `pt`; enter it if it changed.
    /// Returns true if the inner target was (re-)entered (DragOver must then not be forwarded).
    fn retarget(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> bool {
        let folder = crate::panel::drop_folder(self.hwnd(), POINT { x: pt.x, y: pt.y });
        let (same, old, data) = with_state(self.body, |s| {
            let same = matches!((&s.inner, &folder), (Some((a, _)), Some(b)) if a == b);
            if same { (true, None, None) } else { (false, s.inner.take(), s.data.clone()) }
        });
        if same {
            return false;
        }
        if let Some((_, t)) = old {
            unsafe {
                let _ = t.DragLeave();
            }
        }
        let entered = folder.and_then(|f| {
            let t = shell_target(&f)?;
            let data = data?;
            unsafe { t.DragEnter(&data, keys, *pt, effect).ok()? };
            Some((f, t))
        });
        if entered.is_none() {
            unsafe { *effect = DROPEFFECT_NONE };
        }
        with_state(self.body, |s| s.inner = entered);
        true
    }

    fn helper(&self) -> Option<IDropTargetHelper> {
        with_state(self.body, |s| s.helper.clone())
    }
}

impl IDropTarget_Impl for FolderDrop_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows_core::Result<()> {
        let d = data.cloned();
        with_state(self.body, |s| {
            s.data = d.clone();
            s.inner = None;
        });
        self.retarget(keys, pt, effect);
        if let (Some(h), Some(d)) = (self.helper(), d) {
            unsafe {
                let _ = h.DragEnter(self.hwnd(), &d, &POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        if !self.retarget(keys, pt, effect) {
            match with_state(self.body, |s| s.inner.as_ref().map(|(_, t)| t.clone())) {
                Some(t) => unsafe {
                    if t.DragOver(keys, *pt, effect).is_err() {
                        *effect = DROPEFFECT_NONE;
                    }
                },
                None => unsafe { *effect = DROPEFFECT_NONE },
            }
        }
        if let Some(h) = self.helper() {
            unsafe {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows_core::Result<()> {
        let inner = with_state(self.body, |s| {
            s.data = None;
            s.inner.take()
        });
        if let Some((_, t)) = inner {
            unsafe {
                let _ = t.DragLeave();
            }
        }
        if let Some(h) = self.helper() {
            unsafe {
                let _ = h.DragLeave();
            }
        }
        crate::panel::drop_leave(self.hwnd());
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows_core::Result<()> {
        if let Some(h) = self.helper() {
            unsafe {
                let _ = h.Drop(data.as_ref(), &POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        let inner = with_state(self.body, |s| {
            s.data = None;
            s.inner.take()
        });
        match (inner, data.as_ref()) {
            (Some((folder, t)), Some(d)) => unsafe {
                tracing::info!(folder = %folder.display(), "files dropped on folder view");
                if t.Drop(d, keys, *pt, effect).is_err() {
                    *effect = DROPEFFECT_NONE;
                }
            },
            _ => unsafe { *effect = DROPEFFECT_NONE },
        }
        crate::panel::drop_leave(self.hwnd());
        Ok(())
    }
}

/// Register the drop target of a folder-view body (needs OLE initialised on this thread).
pub fn register(body: HWND) {
    let helper: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
    with_state(body.0 as isize, |s| s.helper = helper);
    let target: IDropTarget = FolderDrop { body: body.0 as isize }.into();
    if let Err(e) = unsafe { RegisterDragDrop(body, &target) } {
        tracing::warn!(error = %e, "registering folder-view drop target failed");
    }
}

pub fn revoke(body: HWND) {
    unsafe {
        let _ = RevokeDragDrop(body);
    }
    STATES.with(|s| s.borrow_mut().remove(&(body.0 as isize)));
}
