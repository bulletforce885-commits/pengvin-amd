//! `PENGVIN_NATIVE_MEMCPY=1`: the title's own `vcruntime140.dll` copies and fills answered by the host's (glibc picks its
//! AVX2 or `rep movsb` path for this CPU). Off unless asked, while it is measured.

use std::ffi::{c_int, c_void};

use pengvin_loader::replace::{Entry, replace_all};

const MEMCPY_RVA: usize = 0x12f0;
const MEMSET_RVA: usize = 0x19a0;
const MEMCPY_ENTRY: [u8; 14] = [0x48, 0x8b, 0xc1, 0x4c, 0x8d, 0x15, 0x06, 0xed, 0xff, 0xff, 0x49, 0x83, 0xf8, 0x0f];
const MEMSET_ENTRY: [u8; 14] = [0x4c, 0x8b, 0xd9, 0x0f, 0xb6, 0xd2, 0x49, 0xb9, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01];

unsafe extern "win64" fn host_memmove(dst: *mut c_void, src: *const c_void, count: usize) -> *mut c_void {
    // SAFETY: the title's promise (`count` bytes each).
    unsafe { std::ptr::copy(src.cast::<u8>(), dst.cast::<u8>(), count) };
    dst
}

unsafe extern "win64" fn host_memset(dst: *mut c_void, value: c_int, count: usize) -> *mut c_void {
    // SAFETY: the title's promise (`count` writable bytes at `dst`).
    unsafe { std::ptr::write_bytes(dst.cast::<u8>(), value as u8, count) };
    dst
}

/// # Safety
///
/// The title's DLLs are mapped and none of its threads runs yet.
pub(super) unsafe fn install() {
    if std::env::var("PENGVIN_NATIVE_MEMCPY").as_deref() != Ok("1") {
        return;
    }
    let mut module = std::ptr::null_mut();
    // SAFETY: a NUL-terminated name and a local to write.
    let ok = unsafe { pengvin_win32::loader::GetModuleHandleExA(0, c"vcruntime140.dll".as_ptr(), &mut module) };
    if ok == 0 || module.is_null() {
        tracing::warn!("native memcpy: vcruntime140.dll is not mapped");
        return;
    }
    let base = module as usize;
    let entries = [
        Entry { name: "vcruntime140 memcpy/memmove", at: base + MEMCPY_RVA, expected: &MEMCPY_ENTRY, with: host_memmove as *const () as usize },
        Entry { name: "vcruntime140 memset", at: base + MEMSET_RVA, expected: &MEMSET_ENTRY, with: host_memset as *const () as usize },
    ];
    // SAFETY: both entries were checked against their bytes by `replace_all`; no title thread runs yet.
    match unsafe { replace_all(&entries, &[]) } {
        Ok(_) => tracing::info!("native memcpy: vcruntime140 memcpy, memmove and memset answered by the host's"),
        Err(error) => tracing::warn!(%error, "native memcpy: keeping vcruntime140's own"),
    }
}
