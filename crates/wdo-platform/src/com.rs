use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoUninitialize};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

/// RAII guard for an OLE single-threaded apartment (required for shell COM objects and
/// for drag-and-drop: `RegisterDragDrop` fails with E_OUTOFMEMORY under plain CoInitialize).
pub struct ComApartment {
    ole: bool,
}

impl ComApartment {
    /// Initialise OLE (STA). Use this on the UI thread.
    pub fn ole() -> crate::Result<Self> {
        unsafe { OleInitialize(None)? };
        Ok(Self { ole: true })
    }

    /// Initialise plain COM STA (worker threads that only talk to the shell).
    pub fn sta() -> crate::Result<Self> {
        unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?
        };
        Ok(Self { ole: false })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe {
            if self.ole {
                OleUninitialize();
            } else {
                CoUninitialize();
            }
        }
    }
}
