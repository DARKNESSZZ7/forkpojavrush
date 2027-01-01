//! Hyperbox's four sounds (docs/adr/0031), each through the system's own player: libpulse (which
//! PipeWire also serves), NSSound or `PlaySound`. Not Qt Multimedia: its first sound loads FFmpeg
//! and holds about 87 MB.

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    NewMail,
    /// The person pressed Send.
    Sent,
    /// A mail was not sent.
    Failed,
    Calendar,
}

impl Sound {
    pub const ALL: [Sound; 4] = [Sound::NewMail, Sound::Sent, Sound::Failed, Sound::Calendar];

    /// Its file in `data/sounds`; the macOS bundle has the same names in its Resources.
    pub fn file(self) -> &'static str {
        match self {
            Sound::NewMail => "new-mail.wav",
            Sound::Sent => "sent.wav",
            Sound::Failed => "failed.wav",
            Sound::Calendar => "calendar.wav",
        }
    }

    /// The WAV file: 16-bit stereo PCM at 48 kHz.
    pub fn wav(self) -> &'static [u8] {
        match self {
            Sound::NewMail => include_bytes!("../data/sounds/new-mail.wav"),
            Sound::Sent => include_bytes!("../data/sounds/sent.wav"),
            Sound::Failed => include_bytes!("../data/sounds/failed.wav"),
            Sound::Calendar => include_bytes!("../data/sounds/calendar.wav"),
        }
    }
}

/// Only the app itself makes sound: a test, a capture or a benchmark never calls [`allow`].
static ALLOWED: AtomicBool = AtomicBool::new(false);

pub fn allow() {
    ALLOWED.store(true, Ordering::Relaxed);
}

/// Plays the sound and returns at once. A system without sound output stays silent.
pub fn play(sound: Sound) {
    if !ALLOWED.load(Ordering::Relaxed) {
        return;
    }
    let started = std::thread::Builder::new()
        .name("sound".into())
        .spawn(move || {
            if let Err(e) = crate::sound_impl::play(sound) {
                log::warn!("the sound {} did not play: {e}", sound.file());
            }
        });
    if let Err(e) = started {
        log::warn!("the sound {} did not play: {e}", sound.file());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Linux player reads the samples with no WAV parser: each file must have this layout.
    #[test]
    fn every_sound_is_short_16_bit_stereo_at_48_khz_with_a_plain_header() {
        for sound in Sound::ALL {
            let wav = sound.wav();
            let name = sound.file();
            let u16_at = |at: usize| u16::from_le_bytes([wav[at], wav[at + 1]]);
            let u32_at = |at: usize| u32::from_le_bytes(wav[at..at + 4].try_into().unwrap());
            assert_eq!(
                (&wav[..4], &wav[8..16]),
                (&b"RIFF"[..], &b"WAVEfmt "[..]),
                "{name}"
            );
            assert_eq!((u16_at(20), u16_at(22)), (1, 2), "{name}: PCM, stereo");
            assert_eq!((u32_at(24), u16_at(34)), (48_000, 16), "{name}");
            assert_eq!(&wav[36..40], b"data", "{name}");
            assert_eq!(u32_at(40) as usize, wav.len() - 44, "{name}");
            // Shorter than two seconds.
            assert!(wav.len() < 2 * 48_000 * 4, "{name}");
        }
    }
}
