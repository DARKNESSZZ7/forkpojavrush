//! The delete of a label. Gmail has no folders, so each label inside needs a request of its own.
//!
//! The labels inside go first, the deepest ones before the ones around them, and the label itself
//! last. So a stop in the middle leaves no label without the one above it, and the list of the
//! server says what is left to do: a second call after a stop needs no other record.

use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder;

use crate::GmailSource;
use crate::labels;
use crate::rename::{is_final, is_user};

impl GmailSource {
    /// The emails keep their other labels and stay in All Mail.
    pub(crate) async fn delete_label(&self, id: &str) -> Result<()> {
        let _turn = self.renames.turn.lock().await;
        let labels = self.labels().await?;
        new_folder::deletable(&labels::listed(&labels), id)?;
        let root = labels.iter().find(|l| l.id == id);
        let around = root.map(|l| format!("{}/", l.name)).unwrap_or_default();
        let inside = labels.iter().filter(|l| is_user(l));
        let mut inside: Vec<_> = inside.filter(|l| l.name.starts_with(&around)).collect();
        inside.sort_by_key(|l| std::cmp::Reverse(l.name.matches('/').count()));
        for label in inside {
            self.drop_label(&label.id).await?;
        }
        self.drop_label(id).await
    }

    /// A label that is gone is done.
    async fn drop_label(&self, id: &str) -> Result<()> {
        let refusal = match self.api.delete(&["labels", id]).await {
            Ok(()) | Err(Error::NotFound(_)) => return Ok(()),
            Err(e) if is_final(&e) || matches!(e, Error::Auth(_)) => return Err(e),
            Err(e) => e,
        };
        // Gmail can have done it and then lost the connection.
        match self.labels().await {
            Ok(labels) if labels.iter().all(|l| l.id != id) => Ok(()),
            _ => Err(refusal),
        }
    }
}
