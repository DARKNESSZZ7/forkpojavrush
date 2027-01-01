//! A second way to the clipboard on Wayland. GNOME takes a copy only from the app that has the
//! keyboard focus, so a copy from a notification, with Hyperbox in the background, is refused. It
//! does take one from an X11 app at any time, through Xwayland: this is a small X11 clipboard owner
//! for a short text, which lives until another app copies something.

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Puts `text` on the clipboard from a thread of its own.
pub fn copy(text: String) {
    std::thread::spawn(move || {
        if let Err(e) = Owner::take(text, None).and_then(Owner::serve) {
            log::warn!("no copy in the background: {e}");
        }
    });
}

struct Owner {
    x: RustConnection,
    text: String,
    clipboard: Atom,
    targets: Atom,
    /// The names of UTF-8 text, the usual one first.
    texts: [Atom; 3],
}

impl Owner {
    fn take(text: String, display: Option<&str>) -> Result<Self, Failure> {
        let (x, screen) = x11rb::connect(display)?;
        let root = x.setup().roots[screen].root;
        let window = x.generate_id()?;
        x.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        let atom = |name: &[u8]| -> Result<Atom, Failure> {
            Ok(x.intern_atom(false, name)?.reply()?.atom)
        };
        let clipboard = atom(b"CLIPBOARD")?;
        let targets = atom(b"TARGETS")?;
        let texts = [
            atom(b"UTF8_STRING")?,
            atom(b"text/plain;charset=utf-8")?,
            atom(b"text/plain")?,
        ];
        x.set_selection_owner(window, clipboard, CURRENT_TIME)?;
        if x.get_selection_owner(clipboard)?.reply()?.owner != window {
            return Err("another app keeps the clipboard".into());
        }
        Ok(Self {
            x,
            text,
            clipboard,
            targets,
            texts,
        })
    }

    /// Answers each paste until another app takes the clipboard.
    fn serve(self) -> Result<(), Failure> {
        loop {
            match self.x.wait_for_event()? {
                Event::SelectionRequest(request) => self.answer(&request)?,
                Event::SelectionClear(lost) if lost.selection == self.clipboard => return Ok(()),
                _ => {}
            }
        }
    }

    fn answer(&self, request: &SelectionRequestEvent) -> Result<(), Failure> {
        // An old app names no property: the target is the property then (ICCCM 2.2).
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let known = if request.target == self.targets {
            let mut all = vec![self.targets];
            all.extend(self.texts);
            self.x.change_property32(
                PropMode::REPLACE,
                request.requestor,
                property,
                AtomEnum::ATOM,
                &all,
            )?;
            true
        } else if self.texts.contains(&request.target) {
            self.x.change_property8(
                PropMode::REPLACE,
                request.requestor,
                property,
                request.target,
                self.text.as_bytes(),
            )?;
            true
        } else {
            false
        };
        self.x.send_event(
            false,
            request.requestor,
            EventMask::NO_EVENT,
            SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: request.requestor,
                selection: request.selection,
                target: request.target,
                property: if known { property } else { NONE },
            },
        )?;
        self.x.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use x11rb::protocol::xproto::Window;

    struct Server(Child);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn server() -> (Server, String) {
        let mut child = Command::new("Xvfb")
            .args(["-displayfd", "1", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb");
        let mut number = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut number)
            .unwrap();
        (Server(child), format!(":{}", number.trim()))
    }

    /// What another app gets when it pastes `target`; `None` when the owner refuses it.
    fn paste(x: &RustConnection, window: Window, target: &[u8]) -> Option<(Atom, Vec<u8>)> {
        let atom = |name: &[u8]| x.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let (clipboard, target, into) = (atom(b"CLIPBOARD"), atom(target), atom(b"PASTED"));
        x.convert_selection(window, clipboard, target, into, CURRENT_TIME)
            .unwrap();
        x.flush().unwrap();
        loop {
            if let Event::SelectionNotify(answer) = x.wait_for_event().unwrap() {
                if answer.property == NONE {
                    return None;
                }
                let got = x
                    .get_property(true, window, into, AtomEnum::ANY, 0, 1024)
                    .unwrap()
                    .reply()
                    .unwrap();
                return Some((got.type_, got.value));
            }
        }
    }

    #[test]
    fn other_apps_paste_the_text_until_one_of_them_copies() {
        let (_server, display) = server();
        let owner = Owner::take("482913".into(), Some(&display)).unwrap();
        let utf8 = owner.texts[0];
        let serving = std::thread::spawn(move || owner.serve());

        let (x, screen) = x11rb::connect(Some(&display)).unwrap();
        let window = x.generate_id().unwrap();
        x.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            x.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(
                paste(&x, window, b"UTF8_STRING"),
                Some((utf8, b"482913".to_vec()))
            );
        }
        let (kind, targets) = paste(&x, window, b"TARGETS").unwrap();
        assert_eq!(kind, u32::from(AtomEnum::ATOM));
        assert_eq!(targets.len(), 4 * 4, "TARGETS and three names of text");
        assert_eq!(paste(&x, window, b"image/png"), None);

        let clipboard = x.intern_atom(false, b"CLIPBOARD").unwrap().reply().unwrap();
        x.set_selection_owner(window, clipboard.atom, CURRENT_TIME)
            .unwrap();
        x.flush().unwrap();
        serving.join().unwrap().unwrap();
    }
}
