use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::FindClose;

/// Owns a kernel HANDLE and closes it on drop.
#[derive(Debug)]
pub(crate) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// Takes ownership of `handle`. Returns `None` for a null or invalid handle.
    /// The caller must own `handle` and must not close it elsewhere.
    pub(crate) fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle that only this wrapper owns, so it is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: a kernel HANDLE is a process-wide value. The calls made with it
// (DeviceIoControl, OpenFileById, GetFileInformationByHandle) are thread-safe.
unsafe impl Send for OwnedHandle {}
// SAFETY: shared access only passes the value to the thread-safe kernel calls above.
unsafe impl Sync for OwnedHandle {}

/// Owns a search handle from `FindFirstFileExW` and closes it with `FindClose`.
#[derive(Debug)]
pub(crate) struct FindHandle(HANDLE);

impl FindHandle {
    pub(crate) fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid search handle that only this wrapper owns; it is closed once.
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}
