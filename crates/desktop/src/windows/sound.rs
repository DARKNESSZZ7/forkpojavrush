//! Plays a sound through `PlaySound`.

use std::ptr::null_mut;

use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT};

use crate::sound::Sound;

pub fn play(sound: Sound) -> Result<(), String> {
    // SAFETY: with SND_MEMORY the first argument is the WAV file in memory, not a name.
    let played = unsafe {
        PlaySoundW(
            sound.wav().as_ptr().cast(),
            null_mut(),
            SND_MEMORY | SND_NODEFAULT,
        )
    };
    if played == 0 {
        Err("PlaySound failed".into())
    } else {
        Ok(())
    }
}
