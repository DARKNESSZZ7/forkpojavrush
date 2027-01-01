//! The records of the Accounts that the engine changes by itself: the Folder that the person chose
//! for Archive has another id after a rename over IMAP.

use hyperbox_sync::Event;
use tokio::sync::broadcast::error::RecvError;

use super::Service;

impl Service {
    /// Without this, the next change of a setting would write the old id back.
    pub(super) fn follow_records(&'static self) {
        let mut events = self.engine.events();
        self.spawn(async move {
            loop {
                let ids = match events.recv().await {
                    Ok(Event::AccountChanged { account }) => vec![account],
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => self.accounts().iter().map(|a| a.id).collect(),
                    Err(RecvError::Closed) => return,
                };
                let _changing = self.account_changes.lock().await;
                for id in ids.into_iter().filter(|id| self.has_account(*id)) {
                    if let Err(e) = self.publish_switched(id).await {
                        log::warn!("account {}: its record was not read: {e}", id.0);
                    }
                }
            }
        });
    }
}
