//! Minimal HKCU registry helpers (UTF-16 strings and DWORDs).

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_core::{HSTRING, PCWSTR, PWSTR};

pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn check(r: WIN32_ERROR) -> windows_core::Result<()> {
    if r == ERROR_SUCCESS { Ok(()) } else { Err(windows_core::Error::from_hresult(r.to_hresult())) }
}

pub const READ: REG_SAM_FLAGS = KEY_READ;
pub const READ_WRITE: REG_SAM_FLAGS = REG_SAM_FLAGS(KEY_READ.0 | KEY_SET_VALUE.0);

impl Key {
    /// Open an existing key under HKCU.
    pub fn open_hkcu(path: &str, access: REG_SAM_FLAGS) -> Option<Key> {
        Self::open_in(HKEY_CURRENT_USER, path, access)
    }

    fn open_in(parent: HKEY, path: &str, access: REG_SAM_FLAGS) -> Option<Key> {
        let mut h = HKEY::default();
        let p = HSTRING::from(path);
        let r = unsafe { RegOpenKeyExW(parent, PCWSTR(p.as_ptr()), None, access, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    /// Open or create a key under HKCU.
    pub fn create_hkcu(path: &str) -> windows_core::Result<Key> {
        let mut h = HKEY::default();
        let p = HSTRING::from(path);
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(p.as_ptr()),
                None,
                None,
                Default::default(),
                READ_WRITE,
                None,
                &mut h,
                None,
            )
        })?;
        Ok(Key(h))
    }

    pub fn subkey(&self, name: &str, access: REG_SAM_FLAGS) -> Option<Key> {
        Self::open_in(self.0, name, access)
    }

    /// Names of direct subkeys.
    pub fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0u32;
        loop {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let r =
                unsafe { RegEnumKeyExW(self.0, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
            if r != ERROR_SUCCESS {
                return out;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
            i += 1;
        }
    }

    fn raw(&self, name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let n = HSTRING::from(name);
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        unsafe {
            if RegQueryValueExW(self.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) != ERROR_SUCCESS
            {
                return None;
            }
            let mut buf = vec![0u8; len as usize];
            if RegQueryValueExW(self.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len))
                != ERROR_SUCCESS
            {
                return None;
            }
            buf.truncate(len as usize);
            Some((ty, buf))
        }
    }

    pub fn exists(&self, name: &str) -> bool {
        self.raw(name).is_some()
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        let (_, b) = self.raw(name)?;
        let w: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
        Some(String::from_utf16_lossy(&w))
    }

    pub fn get_dword(&self, name: &str) -> Option<u32> {
        let (ty, b) = self.raw(name)?;
        (ty == REG_DWORD && b.len() >= 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn set_string(&self, name: &str, value: &str) -> windows_core::Result<()> {
        let n = HSTRING::from(name);
        let mut bytes: Vec<u8> = value.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
        bytes.shrink_to_fit();
        check(unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_SZ, Some(&bytes)) })
    }

    pub fn set_dword(&self, name: &str, value: u32) -> windows_core::Result<()> {
        let n = HSTRING::from(name);
        check(unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_DWORD, Some(&value.to_le_bytes())) })
    }

    /// Delete a value; succeeds if it did not exist.
    pub fn delete_value(&self, name: &str) -> windows_core::Result<()> {
        let n = HSTRING::from(name);
        let r = unsafe { RegDeleteValueW(self.0, PCWSTR(n.as_ptr())) };
        if r == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(r) }
    }
}
