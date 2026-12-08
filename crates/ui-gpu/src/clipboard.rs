use kwil_view_model::{Clipboard, ClipboardData};
use std::io;

pub struct SystemClipboard(pub isize);
#[cfg(windows)]
const LIMIT: usize = 16 << 20;
/// How long a busy clipboard is retried. Other programs (the remote
/// desktop clipboard sync, clipboard managers) open it for a moment after
/// every change; the UI thread waits at most this long, then reports it.
#[cfg(windows)]
const OPEN_BUDGET: std::time::Duration = std::time::Duration::from_millis(10);

/// `OpenClipboard`, retried until [`OPEN_BUDGET`] runs out.
#[cfg(windows)]
fn open_clipboard(owner: isize) -> io::Result<()> {
    retry_within(OPEN_BUDGET, || {
        // SAFETY: plain Win32 call; callers close the clipboard on success.
        unsafe { windows_sys::Win32::System::DataExchange::OpenClipboard(owner as _) != 0 }
    })
    .then_some(())
    .ok_or_else(io::Error::last_os_error)
}

/// Calls `attempt` until it succeeds or `budget` has passed (always at
/// least once), yielding the thread between attempts.
#[cfg_attr(not(windows), allow(dead_code))]
fn retry_within(budget: std::time::Duration, mut attempt: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    loop {
        if attempt() {
            return true;
        }
        if start.elapsed() >= budget {
            return false;
        }
        std::thread::yield_now();
    }
}

#[cfg(windows)]
impl Clipboard for SystemClipboard {
    fn set(&mut self, data: ClipboardData) -> io::Result<()> {
        let length = data
            .ranges
            .iter()
            .try_fold(0u64, |n, r| n.checked_add(r.end - r.start))
            .and_then(|n| n.checked_add(data.ranges.len() as u64));
        if length.is_none_or(|n| n > LIMIT as u64) {
            return Err(io::Error::other("Selection exceeds the 16 MiB system clipboard limit"));
        }
        let mut bytes = Vec::new();
        data.write_to(&mut bytes)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| io::Error::other("Selection contains invalid UTF-8; clipboard copy would change bytes"))?;
        if text.contains('\0') {
            return Err(io::Error::other("Selection contains NUL; system clipboard cannot preserve it"));
        }
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            use windows_sys::Win32::{
                Foundation::GlobalFree,
                System::{DataExchange::*, Memory::*},
            };
            open_clipboard(self.0)?;
            struct Close;
            impl Drop for Close {
                fn drop(&mut self) {
                    unsafe {
                        CloseClipboard();
                    }
                }
            }
            let _close = Close;
            let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if memory.is_null() {
                return Err(io::Error::last_os_error());
            }
            let pointer = GlobalLock(memory) as *mut u16;
            if pointer.is_null() {
                GlobalFree(memory);
                return Err(io::Error::last_os_error());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), pointer, wide.len());
            GlobalUnlock(memory);
            if EmptyClipboard() == 0 || SetClipboardData(13, memory).is_null() {
                let error = io::Error::last_os_error();
                GlobalFree(memory);
                return Err(error);
            }
        }
        Ok(())
    }

    fn get(&mut self) -> io::Result<Option<ClipboardData>> {
        self.get_text(LIMIT)?.map(|text| ClipboardData::text(text.as_bytes())).transpose()
    }
}

#[cfg(windows)]
impl SystemClipboard {
    /// Refuse oversized native allocations before decoding or building an edit.
    pub(super) fn get_text(&mut self, limit: usize) -> io::Result<Option<String>> {
        unsafe {
            use windows_sys::Win32::System::{DataExchange::*, Memory::*};
            open_clipboard(self.0)?;
            struct Close;
            impl Drop for Close {
                fn drop(&mut self) {
                    unsafe {
                        CloseClipboard();
                    }
                }
            }
            let _close = Close;
            if IsClipboardFormatAvailable(13) == 0 {
                return Ok(None);
            }
            let memory = GetClipboardData(13);
            if memory.is_null() {
                return Err(io::Error::last_os_error());
            }
            let size = GlobalSize(memory);
            if limit.checked_add(1).and_then(|n| n.checked_mul(2)).is_none_or(|maximum| size > maximum) {
                return Err(io::Error::other(format!("Clipboard exceeds the {limit}-byte text limit")));
            }
            let pointer = GlobalLock(memory) as *const u16;
            if pointer.is_null() {
                return Err(io::Error::last_os_error());
            }
            let wide = std::slice::from_raw_parts(pointer, size / 2);
            let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
            let text = String::from_utf16(&wide[..end]);
            GlobalUnlock(memory);
            let text = text.map_err(|_| io::Error::other("Clipboard contains invalid UTF-16"))?;
            if text.len() > limit {
                return Err(io::Error::other(format!("Clipboard exceeds the {limit}-byte text limit")));
            }
            Ok(Some(text))
        }
    }
}

#[cfg(not(windows))]
impl SystemClipboard {
    pub(super) fn get_text(&mut self, _limit: usize) -> io::Result<Option<String>> {
        Err(io::Error::other("System clipboard unavailable on this backend"))
    }
}

#[cfg(not(windows))]
impl Clipboard for SystemClipboard {
    fn set(&mut self, _data: ClipboardData) -> io::Result<()> {
        let _ = self.0;
        Err(io::Error::other("System clipboard unavailable on this backend"))
    }
    fn get(&mut self) -> io::Result<Option<ClipboardData>> {
        let _ = self.0;
        Err(io::Error::other("System clipboard unavailable on this backend"))
    }
}

#[cfg(test)]
mod tests {
    use super::retry_within;
    use std::time::{Duration, Instant};

    #[test]
    fn a_busy_clipboard_is_retried_until_it_opens() {
        let mut tries = 0;
        assert!(retry_within(Duration::from_secs(5), || {
            tries += 1;
            tries == 3
        }));
        assert_eq!(tries, 3);
    }

    #[test]
    fn a_clipboard_that_stays_busy_gives_up_within_the_budget() {
        let start = Instant::now();
        let mut tries = 0;
        assert!(!retry_within(Duration::from_millis(10), || {
            tries += 1;
            false
        }));
        assert!(tries >= 1);
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
