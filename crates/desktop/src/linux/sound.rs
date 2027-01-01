//! Plays a sound through libpulse, which PipeWire also serves.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use libloading::{Library, Symbol};

use crate::sound::Sound;

/// The samples start after the header that `data/sounds` files have (checked by a test).
const HEADER: usize = 44;
const PLAYBACK: c_int = 1;
const S16LE: c_int = 3;

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

type New = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const c_void,
    *const c_void,
    *mut c_int,
) -> *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type Drain = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type Free = unsafe extern "C" fn(*mut c_void);

/// Loaded at the first sound, not linked: Hyperbox also starts on a system without it.
pub fn play(sound: Sound) -> Result<(), String> {
    let samples = &sound.wav()[HEADER..];
    let spec = SampleSpec {
        format: S16LE,
        rate: 48_000,
        channels: 2,
    };
    let name: &CStr = c"Hyperbox";
    let mut error = 0;
    // SAFETY: the types above are the ones of pulse/simple.h, the strings and the samples
    // live longer than the calls, and the stream is freed once, on every path.
    unsafe {
        let library = Library::new("libpulse-simple.so.0").map_err(|e| e.to_string())?;
        let symbol = |e: libloading::Error| e.to_string();
        let new: Symbol<New> = library.get(b"pa_simple_new\0").map_err(symbol)?;
        let write: Symbol<Write> = library.get(b"pa_simple_write\0").map_err(symbol)?;
        let drain: Symbol<Drain> = library.get(b"pa_simple_drain\0").map_err(symbol)?;
        let free: Symbol<Free> = library.get(b"pa_simple_free\0").map_err(symbol)?;
        let stream = new(
            null(),
            name.as_ptr(),
            PLAYBACK,
            null(),
            name.as_ptr(),
            &spec,
            null(),
            null(),
            &mut error,
        );
        if stream.is_null() {
            return Err(format!("no sound server (PulseAudio error {error})"));
        }
        let played = write(stream, samples.as_ptr().cast(), samples.len(), &mut error) == 0
            && drain(stream, &mut error) == 0;
        free(stream);
        if played {
            Ok(())
        } else {
            Err(format!("PulseAudio error {error}"))
        }
    }
}
