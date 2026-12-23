//! Optional system `libopus.so.0` decoder via `dlopen`, enabled by `PENGVIN_OPUS_C=1`.
//! Falls back to `kodecs-opus` if the flag is unset, the library is missing, or any symbol is absent.

use kodecs_opus::{Decoder as RustDecoder, Error as RustError, Mapping};
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

const OPUS_OK: c_int = 0;
const OPUS_BAD_ARG: c_int = -1;
const OPUS_ALLOC_FAIL: c_int = -7;
const OPUS_RESET_STATE: c_int = 4028;

type CreateFn = unsafe extern "C" fn(fs: c_int, channels: c_int, error: *mut c_int) -> *mut c_void;
type DecodeFloatFn = unsafe extern "C" fn(
    st: *mut c_void,
    data: *const u8,
    len: c_int,
    pcm: *mut f32,
    frame_size: c_int,
    decode_fec: c_int,
) -> c_int;
type CtlResetFn = unsafe extern "C" fn(st: *mut c_void, request: c_int, ...) -> c_int;
type DestroyFn = unsafe extern "C" fn(st: *mut c_void);

#[derive(Clone, Copy)]
struct LibOpus {
    create: CreateFn,
    decode_float: DecodeFloatFn,
    ctl: CtlResetFn,
    destroy: DestroyFn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DecodeError {
    BadArg,
    AllocFail,
    Other(#[allow(dead_code)] i32),
}

impl From<RustError> for DecodeError {
    fn from(err: RustError) -> Self {
        match err {
            RustError::AllocFail => Self::AllocFail,
            RustError::BadArg => Self::BadArg,
            _ => Self::Other(-4),
        }
    }
}

fn map_c_error(code: c_int) -> DecodeError {
    match code {
        OPUS_BAD_ARG => DecodeError::BadArg,
        OPUS_ALLOC_FAIL => DecodeError::AllocFail,
        other => DecodeError::Other(other),
    }
}

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("PENGVIN_OPUS_C").is_some_and(|v| v == "1"))
}

fn load_lib() -> Option<&'static LibOpus> {
    static LIB: OnceLock<Option<LibOpus>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: `c"libopus.so.0"` is a static NUL-terminated library name.
        let handle = unsafe { libc::dlopen(c"libopus.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            tracing::warn!("apu: libopus.so.0 unavailable; falling back to kodecs-opus");
            return None;
        }
        // SAFETY: `handle` is a valid non-null `dlopen` handle and symbol names are NUL-terminated.
        let (create, decode_float, ctl, destroy) = unsafe {
            (
                libc::dlsym(handle, c"opus_decoder_create".as_ptr()),
                libc::dlsym(handle, c"opus_decode_float".as_ptr()),
                libc::dlsym(handle, c"opus_decoder_ctl".as_ptr()),
                libc::dlsym(handle, c"opus_decoder_destroy".as_ptr()),
            )
        };
        if create.is_null() || decode_float.is_null() || ctl.is_null() || destroy.is_null() {
            tracing::warn!("apu: libopus.so.0 missing required symbols; falling back to kodecs-opus");
            // SAFETY: `handle` is valid and no decoder was created from it.
            unsafe { libc::dlclose(handle) };
            return None;
        }
        tracing::info!("apu: using system libopus.so.0 (PENGVIN_OPUS_C=1)");
        // SAFETY: each symbol is non-null and matches the standard libopus C ABI.
        Some(unsafe {
            LibOpus {
                create: std::mem::transmute::<*mut c_void, CreateFn>(create),
                decode_float: std::mem::transmute::<*mut c_void, DecodeFloatFn>(decode_float),
                ctl: std::mem::transmute::<*mut c_void, CtlResetFn>(ctl),
                destroy: std::mem::transmute::<*mut c_void, DestroyFn>(destroy),
            }
        })
    })
    .as_ref()
}

pub(super) struct CDecoder {
    lib: &'static LibOpus,
    ptr: *mut c_void,
    channels: usize,
}

// SAFETY: each `CDecoder` exclusively owns its `OpusDecoder*` instance.
unsafe impl Send for CDecoder {}

impl CDecoder {
    fn new(lib: &'static LibOpus, channels: u8) -> Result<Self, DecodeError> {
        if !matches!(channels, 1 | 2) {
            return Err(DecodeError::BadArg);
        }
        let mut err: c_int = OPUS_OK;
        // SAFETY: `lib.create` is a valid `opus_decoder_create` function pointer.
        let ptr = unsafe { (lib.create)(48_000, c_int::from(channels), &mut err) };
        if ptr.is_null() || err != OPUS_OK {
            if !ptr.is_null() {
                // SAFETY: `ptr` was returned by `opus_decoder_create`.
                unsafe { (lib.destroy)(ptr) };
            }
            return Err(if err != OPUS_OK {
                map_c_error(err)
            } else {
                DecodeError::AllocFail
            });
        }
        Ok(Self {
            lib,
            ptr,
            channels: usize::from(channels),
        })
    }

    fn reset(&mut self) -> Result<(), DecodeError> {
        // SAFETY: `self.ptr` is a live `OpusDecoder*` and `OPUS_RESET_STATE` takes no extra args.
        let rc = unsafe { (self.lib.ctl)(self.ptr, OPUS_RESET_STATE) };
        if rc == OPUS_OK {
            Ok(())
        } else {
            Err(map_c_error(rc))
        }
    }

    fn decode_float(&mut self, data: &[u8], out: &mut [f32]) -> Result<usize, DecodeError> {
        if !out.len().is_multiple_of(self.channels) {
            return Err(DecodeError::BadArg);
        }
        let frame_size = out.len() / self.channels;
        if frame_size == 0 {
            return Err(DecodeError::BadArg);
        }
        let Ok(fs) = c_int::try_from(frame_size) else {
            return Err(DecodeError::BadArg);
        };
        let Ok(len) = c_int::try_from(data.len()) else {
            return Err(DecodeError::BadArg);
        };
        // Passing NULL + 0 invokes standard libopus packet-loss concealment (PLC) for empty/lost packets.
        let data_ptr = if data.is_empty() { ptr::null() } else { data.as_ptr() };
        // SAFETY: `self.ptr` is valid, `data_ptr` is null or readable for `len` bytes, and `out`
        // holds `fs * self.channels` writable `f32` samples.
        let rc = unsafe { (self.lib.decode_float)(self.ptr, data_ptr, len, out.as_mut_ptr(), fs, 0) };
        if rc >= 0 {
            Ok(rc as usize)
        } else {
            Err(map_c_error(rc))
        }
    }
}

impl Drop for CDecoder {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was created by `opus_decoder_create` and is destroyed once here.
        unsafe { (self.lib.destroy)(self.ptr) };
    }
}

pub(super) enum OpusDecoder {
    Rust(RustDecoder),
    C(CDecoder),
}

impl OpusDecoder {
    pub(super) fn new(channels: u8) -> Result<Self, DecodeError> {
        if enabled()
            && let Some(lib) = load_lib()
        {
            return Ok(Self::C(CDecoder::new(lib, channels)?));
        }
        Self::new_rust(channels)
    }

    pub(super) fn new_rust(channels: u8) -> Result<Self, DecodeError> {
        let layout = Mapping::family0(channels)?;
        Ok(Self::Rust(RustDecoder::new(48_000, &layout)?))
    }

    #[cfg(test)]
    pub(super) fn new_c(channels: u8) -> Option<Result<Self, DecodeError>> {
        let lib = load_lib()?;
        Some(CDecoder::new(lib, channels).map(Self::C))
    }

    pub(super) fn reset(&mut self) -> Result<(), DecodeError> {
        match self {
            Self::Rust(d) => d.reset().map_err(DecodeError::from),
            Self::C(d) => d.reset(),
        }
    }

    pub(super) fn decode_float(&mut self, data: &[u8], out: &mut [f32]) -> Result<usize, DecodeError> {
        match self {
            Self::Rust(d) => d.decode_float(data, out).map_err(DecodeError::from),
            Self::C(d) => d.decode_float(data, out),
        }
    }
}
