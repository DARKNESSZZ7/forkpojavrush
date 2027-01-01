//! Plays a sound through NSSound.

use std::time::Duration;

use objc2::AnyThread;
use objc2_app_kit::NSSound;
use objc2_foundation::NSData;

use crate::sound::Sound;

pub fn play(sound: Sound) -> Result<(), String> {
    let data = NSData::with_bytes(sound.wav());
    let player =
        NSSound::initWithData(NSSound::alloc(), &data).ok_or("NSSound does not read the file")?;
    if !player.play() {
        return Err("NSSound did not start".into());
    }
    // It plays on its own, but stops when the last reference goes.
    std::thread::sleep(Duration::from_secs_f64(player.duration() + 0.5));
    Ok(())
}
