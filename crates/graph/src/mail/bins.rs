//! The folders that one call of `apply_all` deletes messages out of for good: Deleted Items, Junk
//! Email and the folders inside Deleted Items.

use hyperbox_core::bins;
use tokio::sync::OnceCell;

use super::GraphMail;
use crate::error::Result;

pub(super) struct Bins {
    /// Deleted Items first.
    pub(super) special: Vec<String>,
    /// Read only for a message that is not in one of the two: most deletes do not need the list.
    in_trash: OnceCell<Vec<String>>,
}

impl Bins {
    /// `false` also for a folder inside Deleted Items while [`GraphMail::is_bin`] did not look.
    pub(super) fn has(&self, folder: &str) -> bool {
        let in_trash = self.in_trash.get().into_iter().flatten();
        self.special.iter().chain(in_trash).any(|f| f == folder)
    }
}

impl GraphMail {
    pub(super) async fn bins(&self) -> Result<Bins> {
        Ok(Bins {
            special: self.trash_and_spam().await?,
            in_trash: OnceCell::new(),
        })
    }

    /// If a message of `folder` can go for good. It asks Graph for the folders once in the life of
    /// `bins`, so a folder that left Deleted Items before this call is safe.
    pub(super) async fn is_bin(&self, bins: &Bins, folder: &str) -> Result<bool> {
        if !bins.has(folder) {
            bins.in_trash
                .get_or_try_init(|| async {
                    let folders = self.list_folders().await?;
                    Ok(bins::Bins::of(&folders).in_trash)
                })
                .await?;
        }
        Ok(bins.has(folder))
    }
}
