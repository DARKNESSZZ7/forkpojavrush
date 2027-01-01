//! The sign-in code of a mail, looked for once: when its body is saved, off the GUI thread.

use hyperbox_core::contract::model::{CODE_LIFETIME_MS, MessageBody, MessageMeta};

/// The sign-in code of a Message whose body just came. Only mail young enough that its code can
/// still be typed is read, so a first sync, old pages and search results cost nothing.
pub(crate) fn code(meta: &MessageMeta, body: &MessageBody, now_ms: i64) -> Option<String> {
    let fresh = now_ms.saturating_sub(meta.date.saturating_mul(1000)) < CODE_LIFETIME_MS;
    if !fresh || meta.flags.draft {
        return None;
    }
    hyperbox_otp::verification_code(&meta.subject, body)
}
