//! A private session bus for the tests that fake a desktop service.
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

/// A private bus with no service activation: the machine's own daemon is never asked.
pub struct Bus {
    daemon: Child,
    pub address: String,
    _config: tempfile::NamedTempFile,
}

impl Bus {
    pub fn start() -> Self {
        let mut config = tempfile::NamedTempFile::new().unwrap();
        config.write_all(br#"<busconfig>
          <type>session</type><listen>unix:tmpdir=/tmp</listen>
          <policy context="default"><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/></policy>
        </busconfig>"#).unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.path().display()))
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().to_owned(),
            _config: config,
        }
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}
